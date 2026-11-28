#!/usr/bin/env python3
"""Fixtures for iOS 13 schemas (ADR 0059 `optional_columns`, ADR 0011 variants).

Derived from existing synthetic fixtures: copy, then drop or rename columns/tables as they
are missing or named in iOS 13; keys are shifted (+1000) so that every
`match` stays unique across all fixtures of a description. Ground truth: the source's rows
with shifted key, without expectations for fields from dropped columns (which are expected as
`null` instead), plus own rows. Own fixtures for reminders (ZREMCDOBJECT) and
workouts (table `workouts` before iOS 16).

Usage: make_ios13_fixtures.py <catalog-dir>
"""
import json, re, shutil, sqlite3, sys
from datetime import datetime, timezone
from pathlib import Path

CAT = Path(sys.argv[1])
OUT = "ios13"
TRUTH = {}  # package -> [truth rows]
SHIFT = 1000


def cocoa(ts):
    return datetime.fromtimestamp(ts + 978307200, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def drop_column(db, table, col):
    """ALTER TABLE … DROP COLUMN, first dropping indexes/triggers that name the column."""
    for name, typ, sql in db.execute(
            "SELECT name, type, sql FROM sqlite_master WHERE tbl_name = ? AND type IN ('index', 'trigger') AND sql IS NOT NULL",
            (table,)).fetchall():
        if re.search(rf"\b{re.escape(col)}\b", sql, re.I):
            db.execute(f'DROP {typ.upper()} "{name}"')
    db.execute(f'ALTER TABLE "{table}" DROP COLUMN "{col}"')


def derive(pkg, src_var, rel, ops, extra=()):
    """Copies fixtures/<pkg>/<src_var>/<rel> (and neighbouring files `extra`) to …/ios13/ and applies `ops`."""
    src = CAT / "fixtures" / pkg / src_var / rel
    dst = CAT / "fixtures" / pkg / OUT / rel
    dst.parent.mkdir(parents=True, exist_ok=True)
    shutil.copyfile(src, dst)
    for name in extra:
        shutil.copyfile(src.parent / name, dst.parent / name)
    db = sqlite3.connect(dst)
    for op in ops:
        if callable(op):
            op(db)
        elif isinstance(op, tuple):
            drop_column(db, *op)
        else:
            db.execute(op)
    db.commit()
    db.execute("VACUUM")
    db.close()
    return dst


def source_truth(pkg, src_var, artifact):
    p = CAT / "truth" / pkg / src_var / "truth.jsonl"
    return [json.loads(l) for l in p.read_text().splitlines() if l.strip() and json.loads(l)["artifact"] == artifact]


def carry(pkg, src_var, artifact, unset=(), nulls=(), key="id", shift=lambda v: str(int(v) + SHIFT), fix=None):
    """Takes over the source's truth: keys shifted, `unset` without expectation, `nulls` expected as null.
    Rows that do not match via the key (except an empty `match`) are dropped (they would not be unique)."""
    out = []
    for r in source_truth(pkg, src_var, artifact):
        m = r.get("match", {})
        if m and set(m) != {key}:
            continue
        if m:
            r["match"] = {key: shift(m[key])}
        for k in ("expect", "expect_types"):
            if k in r:
                r[k] = {f: v for f, v in r[k].items() if f not in unset and f not in nulls}
        if m and nulls:
            r.setdefault("expect", {}).update({f: None for f in nulls})
        if fix and "expect" in r:
            fix(r["expect"])
        if r.get("expect") or r.get("expect_types"):
            r["origin"] = "synthesized"
            out.append(r)
    TRUTH.setdefault(pkg, []).extend(out)


def add(pkg, artifact, match, expect):
    TRUTH.setdefault(pkg, []).append({"artifact": artifact, "match": match, "expect": expect, "origin": "synthesized"})


def attach(path):
    def op(db):
        db.execute("ATTACH ? AS s", (str(path),))
    return op


# --- com.apple.routined -------------------------------------------------------------------------
R = "com.apple.routined"
RREL = "private/var/mobile/Library/Caches/com.apple.routined/"
seed = CAT / "fixtures" / R / "seed" / RREL
new = CAT / "fixtures" / R / "18.0" / RREL

# Cache.sqlite: seed (places, visits) without ZCOURSEACCURACY/ZSPEEDACCURACY/ZSOURCE, plus hints from 18.0
# without ZHORIZONTALUNCERTAINTY.
derive(R, "seed", RREL + "Cache.sqlite", [
    ("ZRTCLLOCATIONMO", "ZCOURSEACCURACY"), ("ZRTCLLOCATIONMO", "ZSPEEDACCURACY"), ("ZRTVISITMO", "ZSOURCE"),
    f"UPDATE ZRTCLLOCATIONMO SET Z_PK = Z_PK + {SHIFT}", f"UPDATE ZRTVISITMO SET Z_PK = Z_PK + {SHIFT}",
    attach(new / "Cache.sqlite"),
    "CREATE TABLE ZRTHINTMO (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZSOURCE INTEGER, ZDATE TIMESTAMP, ZLATITUDE FLOAT, ZLONGITUDE FLOAT)",
    f"INSERT INTO ZRTHINTMO SELECT Z_PK + {SHIFT}, Z_ENT, Z_OPT, ZSOURCE, ZDATE, ZLATITUDE, ZLONGITUDE FROM s.ZRTHINTMO",
])
add(R, "ios/com.apple.routined/cache_locations", {"id": 1001},
    {"latitude": 0.123456, "longitude": 0.654321, "course_accuracy": None, "speed_accuracy": None})
add(R, "ios/com.apple.routined/visits", {"id": 1002}, {"latitude": 0.456789, "visit_source": None})
carry(R, "18.0", "ios/com.apple.routined/hints", nulls={"horizontal_uncertainty"})

# Cloud-V2.sqlite: 18.0 (places) without ZRTMAPITEMMO.ZCATEGORY, plus learned visits from seed without
# ZLOCATIONALTITUDE, all at the first place.
derive(R, "18.0", RREL + "Cloud-V2.sqlite", [
    ("ZRTMAPITEMMO", "ZCATEGORY"),
    f"UPDATE ZRTLEARNEDPLACEMO SET Z_PK = Z_PK + {SHIFT}",
    attach(seed / "Cloud-V2.sqlite"),
    "CREATE TABLE ZRTLEARNEDVISITMO AS SELECT * FROM s.ZRTLEARNEDVISITMO",
    ("ZRTLEARNEDVISITMO", "ZLOCATIONALTITUDE"),
    f"UPDATE ZRTLEARNEDVISITMO SET Z_PK = Z_PK + {SHIFT}, ZPLACE = {SHIFT + 1}, ZDEVICE = (SELECT MIN(Z_PK) FROM ZRTDEVICEMO)",
])
carry(R, "18.0", "ios/com.apple.routined/learned_places", nulls={"place_category"})
add(R, "ios/com.apple.routined/learned_visits", {"id": 1001},
    {"latitude": 0.123456, "altitude": None, "place_name": "Bäckerei Sonnenkorn", "place_category": None})

# Local.sqlite: 18.0 (locations of interest and visits) with iOS 13 columns: ZLOCATIONUNCERTAINTY instead of
# ZLOCATIONHORIZONTALUNCERTAINTY, without altitude/vertical accuracy; no table ZRTVEHICLEMO.
loi_ops = []
for t in ("ZRTLEARNEDLOCATIONOFINTERESTMO", "ZRTLEARNEDLOCATIONOFINTERESTVISITMO"):
    loi_ops += [f"ALTER TABLE {t} RENAME COLUMN ZLOCATIONHORIZONTALUNCERTAINTY TO ZLOCATIONUNCERTAINTY",
                (t, "ZLOCATIONALTITUDE"), (t, "ZLOCATIONVERTICALUNCERTAINTY"), (t, "ZLOCATIONSOURCEACCURACY"),
                f"UPDATE {t} SET Z_PK = Z_PK + {SHIFT}"]
derive(R, "18.0", RREL + "Local.sqlite", loi_ops + [
    f"UPDATE ZRTLEARNEDLOCATIONOFINTERESTVISITMO SET ZLOCATIONOFINTEREST = ZLOCATIONOFINTEREST + {SHIFT}",
    f"UPDATE ZRTLEARNEDLOCATIONOFINTERESTTRANSITIONMO SET ZLOCATIONOFINTEREST = ZLOCATIONOFINTEREST + {SHIFT}",
    "DROP TABLE IF EXISTS ZRTVEHICLEMO",
    # own identifier and label, so that the source's truth rows (match via loi_id/custom_label) stay unique
    "UPDATE ZRTLEARNEDLOCATIONOFINTERESTMO SET ZIDENTIFIER = X'B5' || substr(ZIDENTIFIER, 2), "
    "ZPLACECUSTOMLABEL = ZPLACECUSTOMLABEL || ' alt' WHERE ZIDENTIFIER IS NOT NULL",
])


def loi_fix(e):
    if e.get("loi_id"):
        e["loi_id"] = "B5" + e["loi_id"][2:]
    if e.get("custom_label"):
        e["custom_label"] += " alt"

carry(R, "18.0", "ios/com.apple.routined/locations_of_interest", nulls={"altitude"}, fix=loi_fix)
add(R, "ios/com.apple.routined/locations_of_interest", {"id": "1001"}, {"horizontal_uncertainty": 30.0})
carry(R, "18.0", "ios/com.apple.routined/loi_visits", nulls={"altitude"}, fix=loi_fix)

# --- com.apple.locationd ------------------------------------------------------------------------
L = "com.apple.locationd"
mac_shift = lambda v: f"{int(v.split(':')[0]) + 4096}:{v.split(':')[1]}"
derive(L, "18.0", "private/var/root/Library/Caches/locationd/cache_encryptedB.db", [
    "DROP TABLE NrCellLocation", ("WifiLocation", "ZaxisHarvestTraces"), "UPDATE WifiLocation SET MAC = MAC + 4096",
])
carry(L, "18.0", "ios/com.apple.locationd/wifi_locations", unset={"mac"}, nulls={"zaxis_harvest_traces"}, shift=mac_shift)

# --- com.apple.mobilemail -----------------------------------------------------------------------
M = "com.apple.mobilemail"
derive(M, "18.0", "private/var/mobile/Library/Mail/Envelope Index", [
    ("messages", "global_message_id"),
    f"UPDATE messages SET ROWID = ROWID + {SHIFT}", f"UPDATE recipients SET message = message + {SHIFT}",
], extra=["Protected Index"])
carry(M, "18.0", "ios/com.apple.mobilemail/messages", nulls={"global_message_id"})

# --- com.apple.MobileSMS: no “Recently Deleted” tables (before iOS 16) → empty result --------------
derive("com.apple.MobileSMS", "18.0", "private/var/mobile/Library/SMS/sms.db",
       ["DROP TABLE chat_recoverable_message_join", "DROP TABLE recoverable_message_part"])

# --- com.google.Gmail ---------------------------------------------------------------------------
G = "com.google.Gmail"
derive(G, "18.0", "private/var/mobile/Containers/Data/Application/00000000-0000-4000-8000-000000000002/"
       "Library/Application Support/data/orvel.test@example.com/sqlitedb", [
    ("item_message_attachments", "message_synced_time_ms"),
    f"UPDATE item_message_attachments SET row_id = row_id + {SHIFT}",
])
carry(G, "18.0", "ios/com.google.Gmail/attachments", nulls={"synced"})

# --- com.toyopagroup.picaboo (older app version) -----------------------------------------------
S = "com.toyopagroup.picaboo"
derive(S, "seed", "private/var/mobile/Containers/Data/Application/00000000-0000-4000-8000-000000000001/Documents/"
       "user_scoped/0000000000000000000000000000000000000000000000000000000000000001/arroyo/arroyo.db",
       [("conversation_message", c) for c in ("sender_id", "content_type", "is_saved", "is_viewed_by_user",
                                              "remote_media_count", "quoted_server_message_id")]
       + [f"UPDATE conversation_message SET client_message_id = client_message_id + {SHIFT}"])
carry(S, "seed", "ios/com.toyopagroup.picaboo/messages")
add(S, "ios/com.toyopagroup.picaboo/messages", {"client_message_id": 1001},
    {"conversation_id": "00000000-0000-4000-8000-000000000e01", "created": "2026-04-06T18:00:00Z",
     "sender_id": None, "content_type": None, "is_saved": None, "remote_media_count": None})

# --- com.apple.coreduet -------------------------------------------------------------------------
C = "com.apple.coreduet"
SM = ["DIRECTION", "DERIVEDINTENTIDENTIFIER", "INTERACTIONIDENTIFIER", "RELATEDCONTACTIDENTIFIERS"]
sm_cols = ([f"Z_DKINTENTMETADATAKEY__{c}" for c in SM]
           + ["Z_DKBLUETOOTHMETADATAKEY__ISAPPLEAUDIODEVICE", "Z_DKBLUETOOTHMETADATAKEY__PRODUCTID",
              "Z_DKDISCOVERABILITYSIGNALSMETADATAKEY__CONTEXT", "Z_DKDISCOVERABILITYSIGNALSMETADATAKEY__OSBUILD",
              "Z_DKDISCOVERABILITYSIGNALSMETADATAKEY__USERINFO",
              "Z_DKDIGITALHEALTHMETADATAKEY__ISUSAGETRUSTED", "Z_DKDIGITALHEALTHMETADATAKEY__SAFARIPROFILEID"])
derive(C, "18.0", "private/var/mobile/Library/CoreDuet/Knowledge/knowledgeC.db",
       [("ZSTRUCTUREDMETADATA", c) for c in sm_cols] + [("ZSOURCE", "ZINTENTID"),
                                                         f"UPDATE ZOBJECT SET Z_PK = Z_PK + {SHIFT}"])
carry(C, "18.0", "ios/com.apple.coreduet/app_intents", unset={"direction"},
      nulls={"derived_intent_id", "interaction_id", "related_contact_ids", "intent_id"})
carry(C, "18.0", "ios/com.apple.coreduet/intent_messages", unset={"direction"}, nulls={"interaction_id"})
carry(C, "18.0", "ios/com.apple.coreduet/bluetooth_connections", nulls={"product_id", "apple_audio"})
carry(C, "18.0", "ios/com.apple.coreduet/discoverability_signals", nulls={"os_build", "context", "user_info"})
carry(C, "18.0", "ios/com.apple.coreduet/web_searches")
carry(C, "18.0", "ios/com.apple.coreduet/web_usage", nulls={"safari_profile_id", "usage_trusted"})
derive(C, "18.0", "private/var/mobile/Library/CoreDuet/People/interactionC.db", [
    ("ZINTERACTIONS", "ZUPDATEDATE"), ("ZINTERACTIONS", "ZDERIVEDINTENTIDENTIFIER"), ("ZINTERACTIONS", "ZGROUPNAME"),
    ("ZCONTACTS", "ZPARTICIPANTSTATUS"),
    f"UPDATE ZINTERACTIONS SET Z_PK = Z_PK + {SHIFT}, ZSENDER = ZSENDER + {SHIFT}",
    f"UPDATE ZCONTACTS SET Z_PK = Z_PK + {SHIFT}",
    f"UPDATE Z_2INTERACTIONRECIPIENT SET Z_2RECIPIENTS = Z_2RECIPIENTS + {SHIFT}, Z_3INTERACTIONRECIPIENT = Z_3INTERACTIONRECIPIENT + {SHIFT}",
])
carry(C, "18.0", "ios/com.apple.coreduet/interactions", nulls={"updated", "derived_intent_id", "chat"})
carry(C, "18.0", "ios/com.apple.coreduet/interaction_contacts", nulls={"participant_status"})

# --- com.apple.voicemail: without table map and column label -----------------------------------
V = "com.apple.voicemail"
derive(V, "seed", "private/var/mobile/Library/Voicemail/voicemail.db", ["DROP TABLE map", ("voicemail", "label")])
carry(V, "seed", "ios/com.apple.voicemail/voicemail")

# --- com.apple.Health: workouts before iOS 16 (columns in `workouts`, times in `samples`) ---------
H = "com.apple.Health"
derive(H, "seed", "private/var/mobile/Library/Health/healthdb_secure.sqlite", [
    "DROP TABLE workout_activities", "DROP TABLE workout_statistics", "DROP TABLE workouts",
    "CREATE TABLE workouts (data_id INTEGER PRIMARY KEY, duration REAL, total_energy_burned REAL, "
    "total_basal_energy_burned REAL, total_distance REAL, activity_type INTEGER, goal_type INTEGER, goal REAL, "
    "total_w_steps REAL, total_flights_climbed INTEGER, condenser_version INTEGER, condenser_date REAL)",
    "INSERT INTO workouts VALUES (10, 1800.0, 250.5, 30.25, 5.1, 37, 0, NULL, NULL, NULL, NULL, NULL)",
    "INSERT INTO workouts VALUES (11, 2700.0, 180.0, 40.0, NULL, 13, 0, NULL, NULL, NULL, NULL, NULL)",
])
add(H, "ios/com.apple.Health/workouts", {"id": 10},
    {"workout_id": 10, "start": cocoa(796201200), "end": cocoa(796203000), "activity_type": 37, "location_type": None,
     "duration_s": 1800.0, "active_energy_kcal": 250.5, "resting_energy_kcal": 30.25})
add(H, "ios/com.apple.Health/workouts", {"id": 11},
    {"start": cocoa(796329000), "activity_type": 13, "duration_s": 2700.0, "active_energy_kcal": 180.0})

# --- com.apple.reminders: iOS 13, all entities in ZREMCDOBJECT -----------------------------------
E = "com.apple.reminders"
rp = CAT / "fixtures" / E / OUT / "private/var/mobile/Library/Reminders/Container_v1/Stores/Data-00000000-0000-4000-8000-000000000002.sqlite"
rp.parent.mkdir(parents=True, exist_ok=True)
rp.unlink(missing_ok=True)
db = sqlite3.connect(rp)
db.executescript("""
CREATE TABLE Z_PRIMARYKEY (Z_ENT INTEGER PRIMARY KEY, Z_NAME VARCHAR, Z_SUPER INTEGER, Z_MAX INTEGER);
INSERT INTO Z_PRIMARYKEY VALUES (3, 'REMCDObject', 0, 0), (4, 'REMCDAccount', 3, 1), (8, 'REMCDAlarmLocationTrigger', 6, 1),
  (21, 'REMCDList', 3, 1), (23, 'REMCDReminder', 3, 14);
CREATE TABLE ZREMCDOBJECT (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZMARKEDFORDELETION INTEGER,
  ZACCOUNT INTEGER, ZCOMPLETED INTEGER, ZFLAGGED INTEGER, ZPRIORITY INTEGER, ZLIST INTEGER, ZCOMPLETIONDATE TIMESTAMP,
  ZCREATIONDATE TIMESTAMP, ZDUEDATE TIMESTAMP, ZLASTMODIFIEDDATE TIMESTAMP, ZNAME VARCHAR, ZADDRESS VARCHAR,
  ZTITLE VARCHAR, ZNOTES VARCHAR, ZTITLE1 VARCHAR);
INSERT INTO ZREMCDOBJECT (Z_PK, Z_ENT, Z_OPT, ZMARKEDFORDELETION, ZNAME) VALUES (1, 4, 1, 0, 'quorvin');
INSERT INTO ZREMCDOBJECT (Z_PK, Z_ENT, Z_OPT, ZMARKEDFORDELETION, ZACCOUNT, ZNAME) VALUES (2, 21, 1, 0, 1, 'Werkstatt');
INSERT INTO ZREMCDOBJECT (Z_PK, Z_ENT, Z_OPT, ZTITLE, ZADDRESS) VALUES (5, 8, 1, 'Glimmerweg', 'Glimmerweg 7, Quellental');
INSERT INTO ZREMCDOBJECT (Z_PK, Z_ENT, Z_OPT, ZMARKEDFORDELETION, ZCOMPLETED, ZFLAGGED, ZPRIORITY, ZLIST, ZCOMPLETIONDATE,
  ZCREATIONDATE, ZDUEDATE, ZLASTMODIFIEDDATE, ZNOTES, ZTITLE1) VALUES
  (11, 23, 2, 0, 1, 0, 0, 2, 600000000, 599990000, 600003600, 600000000, NULL, 'Kette oelen'),
  (12, 23, 1, 0, 0, 1, 1, 2, NULL, 600010000, NULL, 600010000, 'vor dem Wochenende', 'Bremsbelaege bestellen'),
  (13, 23, 1, 1, 0, 0, 0, 2, NULL, 600020000, NULL, 600030000, NULL, 'Altes Schloss');
""")
db.commit()
db.close()
add(E, "ios/com.apple.reminders/reminders", {"id": 11},
    {"title": "Kette oelen", "created": cocoa(599990000), "due": cocoa(600003600), "completed_at": cocoa(600000000),
     "completed": True, "flagged": False, "notes": None})
add(E, "ios/com.apple.reminders/reminders", {"id": 12},
    {"title": "Bremsbelaege bestellen", "notes": "vor dem Wochenende", "flagged": True, "completed": False, "due": None})
add(E, "ios/com.apple.reminders/reminders", {"id": 13},
    {"title": "Altes Schloss", "marked_for_deletion": True, "modified": cocoa(600030000)})

for pkg, rows in TRUTH.items():
    p = CAT / "truth" / pkg / OUT / "truth.jsonl"
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_text("".join(json.dumps(r, ensure_ascii=False) + "\n" for r in rows))
