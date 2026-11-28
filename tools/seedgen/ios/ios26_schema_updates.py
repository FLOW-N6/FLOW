"""Fixtures for iOS 26 structures of existing descriptions (new variants, changed columns).

Each block writes one fixture under catalog/fixtures/<package>/<version>/<device path> and the matching
value ground truth (origin "synthesized") under catalog/truth/<package>/<version>/truth.jsonl.
Schemas mirror the table/column layout seen with `flowN6 inspect` on iOS 26; all values are invented
(PII gate: example domains, +999 numbers, coordinates in lat/lon 0..1, fantasy names).
PACKAGES is empty: the seed type lines of these packages are left to their own generators.
"""

from __future__ import annotations

import gzip
import json
import plistlib

import seedlib
from seedlib import CATALOG, COORDS, EMAILS, NAMES, PHONES, cocoa, keyed_archive, plist_file, sqlite_db, t, unix

PACKAGES: list[str] = []


def _in_version(version: str, fn, *args, **kwargs):
    """Run a seedlib writer with fixtures under fixtures/<package>/<version>/ instead of seed/."""
    previous, seedlib.SEED = seedlib.SEED, version
    try:
        return fn(*args, **kwargs)
    finally:
        seedlib.SEED = previous


def _truth(package: str, version: str, lines: list[dict]) -> None:
    p = CATALOG / "truth" / package / version / "truth.jsonl"
    p.parent.mkdir(parents=True, exist_ok=True)
    p.write_text("".join(json.dumps(dict(line, origin="synthesized"), ensure_ascii=False) + "\n" for line in lines),
                 encoding="utf-8")


def _varint(n: int) -> bytes:
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        out.append(b | (0x80 if n else 0))
        if not n:
            return bytes(out)


def _pb(*fields: tuple[int, object]) -> bytes:
    """Minimal protobuf writer: int -> varint, str/bytes -> length-delimited."""
    out = bytearray()
    for num, v in fields:
        if isinstance(v, int):
            out += _varint(num << 3) + _varint(v)
        else:
            b = v.encode() if isinstance(v, str) else bytes(v)
            out += _varint(num << 3 | 2) + _varint(len(b)) + b
    return bytes(out)


# --- Biome IntelligencePlatform.Entity (iOS 26: one table per entity type) -------------------------------

BIOME_ENTITY_DDL = """
CREATE TABLE software (subject INTEGER, identifier TEXT, name TEXT, bundleIdentifier TEXT, applicationIdentifier TEXT,
  publishedBy TEXT, PRIMARY KEY (subject) ON CONFLICT REPLACE);
CREATE TABLE SoftwareChanges (subject ANY, updatedTimestamp DOUBLE, PRIMARY KEY (subject) ON CONFLICT REPLACE);
CREATE TABLE Person (subject INTEGER, identifier TEXT, fullName TEXT, firstNames TEXT, middleNames TEXT, familyNames TEXT,
  names TEXT, phoneticName TEXT, aliases TEXT, dateOfBirth DOUBLE, isCurrentUser BOOLEAN, previousFamilyName TEXT,
  visualIdentifier TEXT, contactIdentifier TEXT, employer TEXT, url TEXT, personRelationship TEXT, locations TEXT,
  emailAddresses TEXT, phoneNumbers TEXT, PRIMARY KEY (subject) ON CONFLICT REPLACE);
CREATE TABLE PersonChanges (subject ANY, updatedTimestamp DOUBLE, PRIMARY KEY (subject) ON CONFLICT REPLACE);
CREATE TABLE Location (subject INTEGER, identifier TEXT, name TEXT, addressString TEXT, latitude DOUBLE, longitude DOUBLE,
  address TEXT, PRIMARY KEY (subject) ON CONFLICT REPLACE);
CREATE TABLE LocationChanges (subject ANY, updatedTimestamp DOUBLE, PRIMARY KEY (subject) ON CONFLICT REPLACE);
CREATE TABLE FlightReservations (subject INTEGER, identifier TEXT, title TEXT, description TEXT, flightNumber TEXT,
  carrierCode TEXT, departureAirportName TEXT, departureAirportCode TEXT, departureAirportLatitude DOUBLE,
  departureAirportLongitude DOUBLE, departureAirportAddress TEXT, departureTime DOUBLE, arrivalAirportName TEXT,
  arrivalAirportCode TEXT, arrivalAirportLatitude DOUBLE, arrivalAirportLongitude DOUBLE, arrivalAirportAddress TEXT,
  arrivalTime DOUBLE, passengerNames TEXT, extractionSource TEXT, PRIMARY KEY (subject) ON CONFLICT REPLACE);
CREATE TABLE FlightReservationChanges (subject ANY, updatedTimestamp DOUBLE, PRIMARY KEY (subject) ON CONFLICT REPLACE);
CREATE TABLE SportsTeams (subject INTEGER, identifier TEXT, isA TEXT, name TEXT, umcId TEXT, qid TEXT, leagueName TEXT,
  imageBytes TEXT, PRIMARY KEY (subject) ON CONFLICT REPLACE);
CREATE TABLE HolidayEvent (subject INTEGER, identifier TEXT, isA TEXT, name TEXT, alternateIds TEXT, occurances TEXT,
  PRIMARY KEY (subject) ON CONFLICT REPLACE);
"""


def biome_entities() -> None:
    sw, person, loc, flight = -4100000000000000001, -4100000000000000002, -4100000000000000003, -4100000000000000004
    team, holiday = -4100000000000000005, -4100000000000000006
    rows = {
        "software": [{"subject": sw, "identifier": "sw:1001", "name": "Lantern Notes", "bundleIdentifier": "com.example.lantern",
                      "applicationIdentifier": "com.example.lantern", "publishedBy": "Example Works"}],
        "SoftwareChanges": [{"subject": sw, "updatedTimestamp": cocoa(t(2, 8, 15))}],
        "Person": [{"subject": person, "identifier": "ps:2001", "fullName": NAMES[0], "firstNames": json.dumps(["Quorvin"]),
                    "familyNames": json.dumps(["Zeltrax"]), "names": json.dumps([NAMES[0]]), "aliases": json.dumps(["Quo"]),
                    "isCurrentUser": 0, "contactIdentifier": "00000000-0000-4000-8000-000000000e01",
                    "emailAddresses": json.dumps([EMAILS[0]]), "phoneNumbers": json.dumps([PHONES[0]])}],
        "PersonChanges": [{"subject": person, "updatedTimestamp": cocoa(t(3, 9, 30))}],
        "Location": [{"subject": loc, "identifier": "lc:3001", "name": None, "addressString": "1 Harbour Lane, Brasston",
                      "latitude": COORDS[1][0], "longitude": COORDS[1][1],
                      "address": json.dumps({"street": "Harbour Lane", "city": "Brasston"})}],
        "LocationChanges": [{"subject": loc, "updatedTimestamp": cocoa(t(4, 18, 0))}],
        "FlightReservations": [{"subject": flight, "identifier": "fl:4001", "title": "Flight XQ 123", "flightNumber": "123",
                                "carrierCode": "XQ", "departureAirportCode": "ZZA", "departureTime": cocoa(t(20, 7, 5)),
                                "arrivalAirportCode": "ZZB", "arrivalTime": cocoa(t(20, 9, 40)),
                                "passengerNames": json.dumps([NAMES[1]])}],
        "FlightReservationChanges": [{"subject": flight, "updatedTimestamp": cocoa(t(5, 11, 0))}],
        "SportsTeams": [{"subject": team, "identifier": "st:5001", "isA": "SportsTeam", "name": json.dumps({"en": "Brasston Otters"}),
                         "leagueName": "Example League"}],
        "HolidayEvent": [{"subject": holiday, "identifier": "hd:6001", "isA": "Holiday", "name": json.dumps({"en": "Lantern Day"}),
                          "alternateIds": json.dumps(["holiday_ZZ_01"]), "occurances": json.dumps([{"ZZ": ["2026-03-21"]}])}],
    }
    _in_version("ios26", sqlite_db, "com.apple.biome",
                "private/var/mobile/Library/Biome/databases/IntelligencePlatform.Entity/IntelligencePlatform.Entity.sqlite3",
                BIOME_ENTITY_DDL, rows)
    a = "ios/com.apple.biome/intelligence_entities"
    _truth("com.apple.biome", "ios26", [
        {"artifact": a, "match": {"id": f"software:{sw}"},
         "expect": {"entity_type": "software", "name": "Lantern Notes", "identifier": "sw:1001", "updated": "2026-03-02T08:15:00Z"}},
        {"artifact": a, "match": {"id": f"person:{person}"},
         "expect": {"entity_type": "person", "name": NAMES[0], "subject": str(person), "updated": "2026-03-03T09:30:00Z"}},
        {"artifact": a, "match": {"id": f"location:{loc}"},
         "expect": {"entity_type": "location", "name": "1 Harbour Lane, Brasston", "latitude": COORDS[1][0],
                    "longitude": COORDS[1][1], "updated": "2026-03-04T18:00:00Z"}},
        {"artifact": a, "match": {"id": f"flight:{flight}"},
         "expect": {"entity_type": "flight_reservation", "name": "Flight XQ 123", "updated": "2026-03-05T11:00:00Z"}},
        {"artifact": a, "match": {"id": f"sports_team:{team}"},
         "expect": {"entity_type": "sports_team", "updated": None, "predicate": None}},
        {"artifact": a, "match": {"id": f"holiday:{holiday}"},
         "expect": {"entity_type": "holiday_event", "identifier": "hd:6001", "latitude": None}},
    ])


# --- DuetExpertCenter notificationAndSuggestionDB.db (iOS 26: WITHOUT ROWID tables keyed by uuid) ---------

DUET_DDL = """
CREATE TABLE notifications (uuid TEXT PRIMARY KEY, receiveTimestamp REAL NOT NULL, deliveryMethod INTEGER NOT NULL,
  urgency INTEGER NOT NULL, bundleId TEXT, threadId TEXT, contactId TEXT, isGroupMessage INTEGER NOT NULL,
  isMessage INTEGER NOT NULL, latestOutcome INTEGER, latestOutcomeTimestamp REAL, isProminent INTEGER NOT NULL,
  isActive INTEGER NOT NULL, numExpansions INTEGER NOT NULL DEFAULT 0, rawIdentifier TEXT, receivedMode TEXT,
  firstUI INTEGER, mostRecentUI INTEGER, deliveryReason INTEGER, recordTimestamp REAL, notificationID TEXT,
  notificationBodyLength INTEGER, notificationTitleLength INTEGER, notificationSubtitleLength INTEGER, summaryLength INTEGER,
  isDeliveredInPrioritySection INTEGER NOT NULL DEFAULT 0, isSummarized INTEGER NOT NULL DEFAULT 0,
  isPartOfStack INTEGER NOT NULL DEFAULT 0, isStackSummary INTEGER NOT NULL DEFAULT 0,
  isDeterminedUrgentByModel INTEGER NOT NULL DEFAULT 0, numberOfNotificationsInStack INTEGER NOT NULL DEFAULT 0,
  notificationPriorityStatus INTEGER NOT NULL DEFAULT 0, notificationSummaryStatus INTEGER NOT NULL DEFAULT 0,
  isPriorityNotificationEnabled INTEGER NOT NULL DEFAULT 0, isNotificationSummaryEnabled INTEGER NOT NULL DEFAULT 0,
  nextAppLaunchTimestamp REAL) WITHOUT ROWID;
CREATE TABLE suggestions (uuid TEXT PRIMARY KEY, createdTimestamp REAL NOT NULL, triggerNotificationUUID TEXT,
  deliverySuggestion BLOB NOT NULL, suggestionType INTEGER NOT NULL, scope INTEGER NOT NULL, entityIdentifier TEXT,
  shownTimestamp REAL, latestOutcome INTEGER NOT NULL, latestOutcomeTimestamp REAL NOT NULL, isActive INTEGER NOT NULL,
  feedbackKey TEXT) WITHOUT ROWID;
CREATE TABLE biome_bookmark (bookmarkName TEXT PRIMARY KEY, updatedTimestamp REAL NOT NULL, bookmarkData BLOB) WITHOUT ROWID;
CREATE TABLE meta (id INTEGER PRIMARY KEY, version INT);
"""


def duet_notifications() -> None:
    n1, n2 = "00000000-0000-4000-8000-0000000026a1", "00000000-0000-4000-8000-0000000026a2"
    s1 = "00000000-0000-4000-8000-0000000026b1"
    rows = {
        "notifications": [
            {"uuid": n1, "receiveTimestamp": cocoa(t(6, 8, 0)), "deliveryMethod": 1, "urgency": 2, "bundleId": "com.example.chat",
             "threadId": "thread-example-26", "contactId": None, "isGroupMessage": 0, "isMessage": 1, "latestOutcome": 3,
             "latestOutcomeTimestamp": cocoa(t(6, 8, 1)), "isProminent": 1, "isActive": 0, "numExpansions": 1,
             "receivedMode": None, "deliveryReason": 5, "notificationBodyLength": 37, "notificationTitleLength": 12,
             "isSummarized": 1},
            {"uuid": n2, "receiveTimestamp": cocoa(t(6, 9, 30)), "deliveryMethod": 2, "urgency": 1, "bundleId": "com.example.news",
             "threadId": None, "contactId": None, "isGroupMessage": 0, "isMessage": 0, "latestOutcome": None,
             "latestOutcomeTimestamp": None, "isProminent": 0, "isActive": 1, "numExpansions": 0},
        ],
        "suggestions": [
            {"uuid": s1, "createdTimestamp": cocoa(t(6, 9, 31)), "triggerNotificationUUID": n2, "deliverySuggestion": b"\x00",
             "suggestionType": 2, "scope": 1, "entityIdentifier": "com.example.news", "shownTimestamp": cocoa(t(6, 9, 32)),
             "latestOutcome": 1, "latestOutcomeTimestamp": cocoa(t(6, 9, 40)), "isActive": 0, "feedbackKey": "fk-example-1"},
        ],
        "meta": [{"id": 1, "version": 12}],
    }
    _in_version("ios26", sqlite_db, "com.apple.duetexpertd",
                "private/var/mobile/Library/DuetExpertCenter/notificationAndSuggestionDB.db", DUET_DDL, rows)
    h, s = "ios/com.apple.duetexpertd/notification_history", "ios/com.apple.duetexpertd/notification_suggestions"
    _truth("com.apple.duetexpertd", "ios26", [
        {"artifact": h, "match": {"id": n1},
         "expect": {"uuid": n1, "timestamp": "2026-03-06T08:00:00Z", "latest_outcome_time": "2026-03-06T08:01:00Z",
                    "bundle_id": "com.example.chat", "is_message": True, "urgency": 2, "body_length": 37, "title_length": 12,
                    "is_summarized": True, "thread_id": "thread-example-26"}},
        {"artifact": h, "match": {"id": n2},
         "expect": {"timestamp": "2026-03-06T09:30:00Z", "bundle_id": "com.example.news", "latest_outcome_time": None,
                    "is_active": True, "is_summarized": False}},
        {"artifact": s, "match": {"id": s1},
         "expect": {"uuid": s1, "timestamp": "2026-03-06T09:31:00Z", "shown_time": "2026-03-06T09:32:00Z",
                    "latest_outcome_time": "2026-03-06T09:40:00Z", "suggestion_type": 2, "entity_identifier": "com.example.news",
                    "trigger_notification_uuid": n2}},
    ])


# --- geod PDPlaceCache.db (iOS 26: expiretime in pdplaces, text keys) ------------------------------------

GEOD_DDL = """
CREATE TABLE locale (rowid INTEGER PRIMARY KEY NOT NULL, locale TEXT NOT NULL);
CREATE TABLE maps_url (rowid INTEGER PRIMARY KEY NOT NULL, short_url TEXT NOT NULL UNIQUE, long_url TEXT NOT NULL UNIQUE,
  expire_time INT NOT NULL);
CREATE TABLE pdplaces (pdplacehash TEXT PRIMARY KEY NOT NULL, expiretime INT NOT NULL, pdplace BLOB NOT NULL);
CREATE TABLE pdplacelookup (requestkey TEXT PRIMARY KEY NOT NULL, pdplacehash TEXT NOT NULL, lastaccesstime INT NOT NULL);
"""


def geod_place_cache() -> None:
    place = _pb((1, _pb((1, "Lantern Cafe"), (2, "1 Harbour Lane, Brasston"))))
    rows = {
        "locale": [{"rowid": 1, "locale": "en_ZZ"}],
        "pdplaces": [{"pdplacehash": "ph-example-0000000000026a", "expiretime": int(cocoa(t(7, 10, 0))), "pdplace": place}],
        "pdplacelookup": [
            {"requestkey": "rq-example-26-1", "pdplacehash": "ph-example-0000000000026a", "lastaccesstime": int(cocoa(t(6, 10, 0)))},
            {"requestkey": "rq-example-26-2", "pdplacehash": "ph-example-0000000000026b", "lastaccesstime": int(cocoa(t(6, 11, 0)))},
        ],
    }
    _in_version("ios26", sqlite_db, "com.apple.geod", "private/var/mobile/Library/Caches/com.apple.geod/Vault/PDPlaceCache.db",
                GEOD_DDL, rows)
    a = "ios/com.apple.geod/pd_place_cache"
    _truth("com.apple.geod", "ios26", [
        {"artifact": a, "match": {"request_key": "rq-example-26-1"},
         "expect": {"timestamp": "2026-03-06T10:00:00Z", "expire_time": "2026-03-07T10:00:00Z",
                    "pdplace_hash": "ph-example-0000000000026a"}},
        {"artifact": a, "match": {"request_key": "rq-example-26-2"},
         "expect": {"timestamp": "2026-03-06T11:00:00Z", "expire_time": None}},
    ])


# --- Siri Remembers siriremembers2.sqlite3 (iOS 26, GRDB: interactions + entities) -----------------------

SIRI_DDL = """
CREATE TABLE grdb_migrations (identifier TEXT NOT NULL PRIMARY KEY);
CREATE TABLE configs (key TEXT PRIMARY KEY, value TEXT);
CREATE TABLE processedInteractions (id TEXT PRIMARY KEY, date DATETIME);
CREATE TABLE interactions ("rowid" INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT UNIQUE, deviceId TEXT NOT NULL COLLATE NOCASE,
  domain TEXT NOT NULL COLLATE NOCASE, type TEXT NOT NULL COLLATE NOCASE, bundleId TEXT NOT NULL COLLATE NOCASE,
  isDonatedBySiri BOOLEAN NOT NULL, donorStream INTEGER NOT NULL, direction INTEGER NOT NULL, handlingStatus INTEGER NOT NULL,
  startDate DATETIME NOT NULL, durationSeconds INTEGER NOT NULL, fields TEXT, contentHash INTEGER NOT NULL,
  isLocal BOOLEAN NOT NULL DEFAULT 1, devicePlatform INTEGER NOT NULL DEFAULT 0, sharedUserId TEXT NOT NULL DEFAULT '' COLLATE NOCASE,
  userDonatorType INTEGER NOT NULL DEFAULT 0);
CREATE TABLE entities ("rowid" INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT NOT NULL, type TEXT NOT NULL COLLATE NOCASE,
  fields TEXT NOT NULL, fieldsTokens TEXT NOT NULL, createdAt DATETIME NOT NULL, updatedAt DATETIME NOT NULL, UNIQUE (id, type));
CREATE TABLE interactionEntities (interactionRowid INTEGER NOT NULL REFERENCES interactions(rowid) ON DELETE CASCADE,
  entityRowid INTEGER NOT NULL REFERENCES entities(rowid) ON DELETE CASCADE, parameter TEXT NOT NULL COLLATE NOCASE,
  PRIMARY KEY (interactionRowid, entityRowid));
"""


def siri_remembers() -> None:
    base = {"deviceId": "device-example-1", "donorStream": 1, "handlingStatus": 0, "contentHash": 1, "isLocal": 1}
    rows = {
        "grdb_migrations": [{"identifier": "v1"}],
        "interactions": [
            dict(base, rowid=101, id="00000000-0000-4000-8000-0000000026c1", domain="Messages", type="SendMessage",
                 bundleId="com.example.chat", isDonatedBySiri=0, direction=1, startDate="2026-03-08 10:00:00.000",
                 durationSeconds=0, fields='{"content":"redacted-example"}'),
            dict(base, rowid=102, id="00000000-0000-4000-8000-0000000026c2", domain="Calls", type="StartCall",
                 bundleId="com.example.phone", isDonatedBySiri=1, direction=2, startDate="2026-03-08 11:30:15.000",
                 durationSeconds=95, fields=None),
        ],
        "entities": [
            {"rowid": 1, "id": PHONES[1], "type": "Person", "fields": json.dumps({"name": NAMES[1]}),
             "fieldsTokens": f"name={NAMES[1]}\n", "createdAt": cocoa(t(8, 9, 0)), "updatedAt": cocoa(t(8, 9, 0))},
            {"rowid": 2, "id": PHONES[2], "type": "Person", "fields": json.dumps({"name": NAMES[2]}),
             "fieldsTokens": f"name={NAMES[2]}\n", "createdAt": cocoa(t(8, 9, 1)), "updatedAt": cocoa(t(8, 9, 1))},
        ],
        "interactionEntities": [
            {"interactionRowid": 101, "entityRowid": 1, "parameter": "recipients"},
            {"interactionRowid": 102, "entityRowid": 2, "parameter": "senderHandle"},
        ],
    }
    _in_version("ios26", sqlite_db, "com.apple.siri.inference",
                "private/var/mobile/Library/com.apple.siri.inference/siriremembers2.sqlite3", SIRI_DDL, rows)
    a = "ios/com.apple.siri.inference/siri_intents"
    _truth("com.apple.siri.inference", "ios26", [
        {"artifact": a, "match": {"intent_uuid": "00000000-0000-4000-8000-0000000026c1"},
         "expect": {"id": "101", "timestamp": "2026-03-08T10:00:00Z", "domain": "Messages", "verb": "SendMessage",
                    "bundle_id": "com.example.chat", "direction": "outgoing", "donated_by_siri": False,
                    "recipient": f"name={NAMES[1]}\n", "sender_id": None, "parameters": '{"content":"redacted-example"}'}},
        {"artifact": a, "match": {"intent_uuid": "00000000-0000-4000-8000-0000000026c2"},
         "expect": {"id": "102", "timestamp": "2026-03-08T11:30:15Z", "domain": "Calls", "duration_s": 95.0,
                    "direction": "incoming", "donated_by_siri": True, "sender_id": PHONES[2], "recipient": None}},
    ])


# --- wifianalyticsd DeviceAnalyticsModel.sqlite (iOS 26: ZMOSTRECENTCHANNEL, ZBSSCOUNT) --------------------

WIFIA_DDL = """
CREATE TABLE ZNETWORK (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZAUTHFLAGS INTEGER, ZBSSCOUNT INTEGER,
  ZCOLOCATEDSTATE INTEGER, ZHAS2GHZ INTEGER, ZHAS5GHZ INTEGER, ZHAS6GHZ INTEGER, ZISHOME INTEGER, ZISLONGTERMNETWORK INTEGER,
  ZISMOVING INTEGER, ZISOMNIPRESENT INTEGER, ZISPUBLIC INTEGER, ZISWORK INTEGER, ZLATESTCOMPLETEWEEKUSAGESECONDS INTEGER,
  ZNETWORKSCORE INTEGER, ZSSID VARCHAR, ZOPAQUE BLOB);
CREATE TABLE ZBSS (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZAUTOLEAVERSSI INTEGER, ZISEDGEFORJOIN INTEGER,
  ZISEDGEFORLEAVE INTEGER, ZMOSTRECENTBAND INTEGER, ZMOSTRECENTCHANNEL INTEGER, ZPHYMODE INTEGER, ZLAN INTEGER,
  ZNETWORK INTEGER, ZLASTSEEN TIMESTAMP, ZBSSID VARCHAR, ZOPAQUE BLOB);
CREATE TABLE ZGEOTAG (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZTAGGEDCOUNT INTEGER, ZBSS INTEGER,
  ZDATE TIMESTAMP, ZLATITUDE FLOAT, ZLONGITUDE FLOAT);
"""


def wifi_analytics() -> None:
    rows = {
        "ZNETWORK": [{"Z_PK": 11, "Z_ENT": 9, "Z_OPT": 1, "ZBSSCOUNT": 2, "ZISHOME": 1, "ZISWORK": 0, "ZISLONGTERMNETWORK": 1,
                      "ZISMOVING": 0, "ZISOMNIPRESENT": 0, "ZISPUBLIC": 0, "ZLATESTCOMPLETEWEEKUSAGESECONDS": 86400,
                      "ZSSID": "Lantern Home"}],
        "ZBSS": [{"Z_PK": 21, "Z_ENT": 2, "Z_OPT": 1, "ZAUTOLEAVERSSI": -78, "ZISEDGEFORJOIN": 0, "ZISEDGEFORLEAVE": 1,
                  "ZMOSTRECENTBAND": 2, "ZMOSTRECENTCHANNEL": 36, "ZNETWORK": 11, "ZLASTSEEN": cocoa(t(9, 21, 0)),
                  "ZBSSID": "00:00:5e:00:53:26"},
                 {"Z_PK": 22, "Z_ENT": 2, "Z_OPT": 1, "ZMOSTRECENTBAND": 1, "ZMOSTRECENTCHANNEL": 6, "ZNETWORK": 11,
                  "ZLASTSEEN": cocoa(t(9, 21, 5)), "ZBSSID": "00:00:5e:00:53:27"}],
        "ZGEOTAG": [{"Z_PK": 31, "Z_ENT": 4, "Z_OPT": 1, "ZTAGGEDCOUNT": 5, "ZBSS": 21, "ZDATE": cocoa(t(9, 20, 0)),
                     "ZLATITUDE": COORDS[2][0], "ZLONGITUDE": COORDS[2][1]}],
    }
    _in_version("26.3", sqlite_db, "com.apple.wifianalyticsd",
                "private/var/root/Library/Application Support/com.apple.wifianalyticsd/DeviceAnalyticsModel.sqlite", WIFIA_DDL, rows)
    _truth("com.apple.wifianalyticsd", "26.3", [
        {"artifact": "ios/com.apple.wifianalyticsd/bss", "match": {"id": "21"},
         "expect": {"bssid": "00:00:5e:00:53:26", "last_seen": "2026-03-09T21:00:00Z", "channel": 36, "band": 2,
                    "ssid": "Lantern Home", "is_home": True, "is_public": False, "network_bss_count": 2, "week_usage_s": 86400,
                    "usage_rank": None, "is_edge_for_leave": True}},
        {"artifact": "ios/com.apple.wifianalyticsd/bss", "match": {"id": "22"},
         "expect": {"bssid": "00:00:5e:00:53:27", "channel": 6, "band": 1, "auto_leave_rssi": None}},
        {"artifact": "ios/com.apple.wifianalyticsd/geotags", "match": {"id": "31"},
         "expect": {"timestamp": "2026-03-09T20:00:00Z", "latitude": COORDS[2][0], "longitude": COORDS[2][1], "tagged_count": 5,
                    "bssid": "00:00:5e:00:53:26", "channel": 36, "ssid": "Lantern Home"}},
    ])


# --- Instagram story reel cache (newer app: dateReceivedFromServer Unix seconds, numeric mediaType) --------

def instagram_stories() -> None:
    def item(media: str, user: str, user_pk: str, taken, received, mtype: int, caption):
        return {"pk": f"{media}_{user_pk}", "taken_at": unix(taken), "device_timestamp": unix(taken) * 1_000_000,
                "dateReceivedFromServer": unix(received), "mediaType": mtype, "original_media_type": mtype,
                "caption": {"text": caption} if caption else None, "lastParsedDate": unix(received),
                "user": {"userName": user, "pk": user_pk},
                "image_versions2": {"candidates": [{"url": f"https://cdn.example.com/s/{media}.jpg", "width": 1080, "height": 1920}]}}
    items = [item("3000000000000002601", "lumen.example", "1000000261", t(10, 18, 0), t(10, 19, 30), 1, None),
             item("3000000000000002602", "lumen.example", "1000000261", t(10, 18, 20), t(10, 19, 30), 2, "Harbour at dusk")]
    _in_version("26", seedlib.bytes_file, "com.burbn.instagram",
                "private/var/mobile/Containers/Data/Application/00000000-0000-4000-8000-000000000026/Library/Caches/"
                "com.burbn.instagram.storiesreelmediacache-1000000260/fedcba9876543210fedcba9876543210", keyed_archive(items))
    a = "ios/com.burbn.instagram/stories_cache"
    _truth("com.burbn.instagram", "26", [
        {"artifact": a, "match": {"id": "3000000000000002601_1000000261"},
         "expect": {"taken_at": "2026-03-10T18:00:00Z", "received": "2026-03-10T19:30:00Z", "media_type": "image",
                    "username": "lumen.example", "user_id": "1000000261", "caption": None, "width": 1080}},
        {"artifact": a, "match": {"id": "3000000000000002602_1000000261"},
         "expect": {"taken_at": "2026-03-10T18:20:00Z", "received": "2026-03-10T19:30:00Z", "media_type": "video",
                    "original_media_type": 2, "caption": "Harbour at dusk", "height": 1920}},
    ])


# --- iTunesMetadata.plist with flags only (no softwareVersionBundleId) ------------------------------------

def installed_app_stub() -> None:
    uuid = "00000000-0000-4000-8000-0000000000b4"
    _in_version("26", plist_file, "com.apple.mobile.installation",
                f"private/var/containers/Bundle/Application/{uuid}/iTunesMetadata.plist",
                {"DeviceBasedVPP": False, "gameCenterEnabled": False, "gameCenterEverEnabled": False, "hasMessagesExtension": False,
                 "is-auto-download": False, "is-purchased-redownload": False, "isB2BCustomApp": False, "isFactoryInstall": False,
                 "launchProhibited": False, "rating": {"rank": 100}, "sideLoadedDeviceBasedVPP": False, "subgenres": []})
    _truth("com.apple.mobile.installation", "26", [
        {"artifact": "ios/com.apple.mobile.installation/installed_apps", "match": {"container_uuid": uuid},
         "expect": {"bundle_id": None, "name": None, "redownload": False, "purchase_date": None}},
    ])


# --- Keyboard user_model_database.sqlite (transient counters per input mode) ------------------------------

KEYBOARD_DDL = """
CREATE TABLE properties (ROWID INTEGER PRIMARY KEY, key, value, UNIQUE (key));
CREATE TABLE usermodeldurablerecords (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, key TEXT NOT NULL, value INTEGER DEFAULT 0,
  creation_date REAL DEFAULT 0, last_update_date REAL DEFAULT 0, journaled);
CREATE TABLE usermodeltransientrecords (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, key TEXT NOT NULL, input_mode TEXT NOT NULL,
  value INTEGER DEFAULT 0, secondary_value INTEGER DEFAULT 0, real_value REAL DEFAULT 0, properties BLOB,
  last_update_date REAL DEFAULT 0, journaled);
"""


def keyboard_transient() -> None:
    props = keyed_archive({"inputLanguage": "zz", "inputRegion": "ZZ", "layoutName": "Example-QWERTY", "keyboardType": 0,
                           "userInterfaceIdiom": 0, "inputVariant": "", "keyboardConfiguration": "default"})
    rows = {
        "properties": [{"ROWID": 1, "key": "example_property", "value": 2}],
        "usermodeldurablerecords": [{"ROWID": 1, "key": "kbd.example.durable", "value": 12,
                                     "creation_date": unix(t(1, 8, 0)) + 0.5, "last_update_date": unix(t(11, 8, 0)) + 0.5}],
        "usermodeltransientrecords": [
            {"ROWID": 3001, "key": "kbd.example.wordsTyped", "input_mode": "zz_ZZ", "value": 42, "secondary_value": 0,
             "real_value": 0.0, "properties": props, "last_update_date": unix(t(11, 9, 15)) + 0.25},
            {"ROWID": 3002, "key": "kbd.example.autocorrections", "input_mode": "zz_ZZ", "value": 3, "secondary_value": 1,
             "real_value": 0.0, "properties": None, "last_update_date": unix(t(11, 9, 20))},
        ],
    }
    _in_version("26.3", sqlite_db, "com.apple.keyboard", "private/var/mobile/Library/Keyboard/user_model_database.sqlite",
                KEYBOARD_DDL, rows)
    a = "ios/com.apple.keyboard/transient_usage_stats"
    _truth("com.apple.keyboard", "26.3", [
        {"artifact": a, "match": {"id": "3001"},
         "expect": {"name": "kbd.example.wordsTyped", "input_mode": "zz_ZZ", "value": 42, "secondary_value": 0,
                    "last_update": "2026-03-11T09:15:00Z", "layout_name": "Example-QWERTY", "input_language": "zz"}},
        {"artifact": a, "match": {"id": "3002"},
         "expect": {"name": "kbd.example.autocorrections", "value": 3, "secondary_value": 1, "layout_name": None,
                    "last_update": "2026-03-11T09:20:00Z"}},
    ])


def generate() -> None:
    biome_entities()
    duet_notifications()
    geod_place_cache()
    siri_remembers()
    wifi_analytics()
    instagram_stories()
    installed_app_stub()
    keyboard_transient()
