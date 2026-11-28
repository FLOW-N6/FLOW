"""Siri Suggestions (suggestd) fixture: mobile/Library/Suggestions/entities.db (iOS 26).

Structure from `flowN6 inspect` of an iOS 26.3 entities.db: entity (contacts found in messages/mail, entityType 4),
contactDetails (phone numbers, social-profile identifiers per entity), urls (links received in messages).
The values below are invented; the `tags` text follows the stored layout "|<TAG>:<value>|...".
"""

from seedlib import sqlite_db_v, t, unix, write_synth_truth

PACKAGES: list[str] = []          # no seed truth; value checks are written by generate()
PKG = "com.apple.suggestions"
VER = "26.3"
DB = "private/var/mobile/Library/Suggestions/entities.db"

DDL = """
CREATE TABLE entity (id INTEGER PRIMARY KEY AUTOINCREMENT,entityKey TEXT NOT NULL,entityType INTEGER NOT NULL,author TEXT,content TEXT,
  contentRangeOfInterest TEXT,title TEXT COLLATE NOCASE,timeRangeStart REAL,timeRangeEnd REAL,floatingRange INTEGER,
  timeRangeStartUTCOffsetSeconds INTEGER,timeRangeEndUTCOffsetSeconds INTEGER,creationTimestamp REAL,updateTimestamp REAL,
  indexTimestamp REAL,lastSeenTimestamp REAL,tags TEXT,structuredData BLOB,quality REAL,locations BLOB,masterEntityId INTEGER DEFAULT -1,
  groupId INTEGER DEFAULT -1,state INTEGER DEFAULT 0,contentHash TEXT,downloadState INTEGER DEFAULT 0, contentHashBlob BLOB,
  pendingGeocode BOOLEAN DEFAULT false, harvestedOnBuild TEXT, curatedDupe BOOLEAN DEFAULT false);
CREATE TABLE extractionInfos (id INTEGER PRIMARY KEY AUTOINCREMENT, extractionType INTEGER NOT NULL, modelVersion NUM NOT NULL, confidence NUM NOT NULL);
CREATE TABLE contactDetails (id INTEGER PRIMARY KEY AUTOINCREMENT,value TEXT NOT NULL,type INTEGER NOT NULL,label TEXT,entityId INTEGER NOT NULL,
  duplicateKey TEXT NOT NULL,sourceKey TEXT,extractionInfoId INTEGER NOT NULL);
CREATE TABLE urls (id INTEGER PRIMARY KEY AUTOINCREMENT,url TEXT NOT NULL,received_from_handle TEXT,bundle_id TEXT NOT NULL,group_id TEXT,
  doc_id TEXT NOT NULL,seconds_from_1970 REAL NOT NULL, title TEXT, document_title TEXT, document_seconds_from_1970 REAL,
  document_time_interval REAL NOT NULL DEFAULT 0, flags INTEGER NOT NULL DEFAULT 0);
"""


def generate() -> None:
    c1, c2 = t(12, 9, 30, month=10), t(14, 18, 5, month=10)
    sms = "com.apple.MobileSMS"
    sqlite_db_v(PKG, VER, DB, DDL, {
        "entity": [
            {"id": 1, "entityKey": "|social-profile|\\|+99955501001\\|com.apple.MobileSMS", "entityType": 4, "author": "",
             "title": "Quorvin Zeltrax", "creationTimestamp": unix(c1) + 0.25, "updateTimestamp": 0.0, "indexTimestamp": unix(c1) + 0.5,
             "lastSeenTimestamp": unix(c2), "tags": f"|IBID:{sms}|IUID:00000000-0000-4000-8000-00000000a001|IGID:chat-0001|CD:|ID:+99955501001",
             "masterEntityId": 1, "groupId": -1, "state": 1, "harvestedOnBuild": "23D0000"},
            {"id": 2, "entityKey": "|social-profile|\\|taddeo@example.net\\|net.whatsapp.WhatsApp", "entityType": 4, "author": "",
             "title": "Taddeo Fennwick", "creationTimestamp": unix(c2), "updateTimestamp": 0.0, "indexTimestamp": unix(c2) + 1,
             "lastSeenTimestamp": unix(c2) + 60, "tags": "|IBID:net.whatsapp.WhatsApp|IUID:00000000-0000-4000-8000-00000000a002|CD:",
             "masterEntityId": 2, "groupId": -1, "state": 1, "harvestedOnBuild": "23D0000"},
        ],
        "extractionInfos": [{"id": 1, "extractionType": 0, "modelVersion": 0, "confidence": 0.5},
                            {"id": 2, "extractionType": 16, "modelVersion": 0, "confidence": 0.5}],
        "contactDetails": [
            {"id": 1, "value": "+99955501001", "type": 0, "label": None, "entityId": 1, "duplicateKey": "|0|+99955501001",
             "sourceKey": None, "extractionInfoId": 1},
            {"id": 2, "value": "|+99955501001|quorvin@example.org|com.apple.MobileSMS|Quorvin", "type": 4, "label": None, "entityId": 1,
             "duplicateKey": "|4|quorvin@example.org", "sourceKey": None, "extractionInfoId": 2},
            {"id": 3, "value": "taddeo@example.net", "type": 4, "label": "work", "entityId": 2, "duplicateKey": "|4|taddeo@example.net",
             "sourceKey": None, "extractionInfoId": 2},
        ],
        "urls": [
            {"id": 1, "url": "https://www.example.org/lantern/guide", "received_from_handle": "+99955501001", "bundle_id": sms,
             "group_id": "any;-;+99955501001", "doc_id": "00000000-0000-4000-8000-00000000b001", "seconds_from_1970": unix(c1) + 12.5,
             "title": "Lantern guide", "document_title": None, "document_seconds_from_1970": unix(c1) + 10, "flags": 16},
            {"id": 2, "url": "https://maps.example.com/place/harbour", "received_from_handle": None, "bundle_id": sms,
             "group_id": "chat-0001", "doc_id": "00000000-0000-4000-8000-00000000b002", "seconds_from_1970": unix(c2),
             "title": None, "document_title": None, "document_seconds_from_1970": None, "flags": 16},
        ],
    })
    cd, ul = "ios/com.apple.suggestions/contact_details", "ios/com.apple.suggestions/shared_links"
    write_synth_truth(PKG, VER, [cd, ul], [
        {"artifact": cd, "match": {"id": "1"}, "expect": {
            "value": "+99955501001", "detail_type": 0, "name": "Quorvin Zeltrax", "entity_type": 4, "source_bundle": sms,
            "created": "2026-10-12T09:30:00Z", "last_seen": "2026-10-14T18:05:00Z"}},
        {"artifact": cd, "match": {"id": "3"}, "expect": {
            "value": "taddeo@example.net", "detail_type": 4, "label": "work", "name": "Taddeo Fennwick",
            "source_bundle": "net.whatsapp.WhatsApp", "created": "2026-10-14T18:05:00Z"}},
        {"artifact": ul, "match": {"id": "1"}, "expect": {
            "url": "https://www.example.org/lantern/guide", "sender_id": "+99955501001", "app": sms, "chat": "any;-;+99955501001",
            "timestamp": "2026-10-12T09:30:12Z", "title": "Lantern guide", "document_time": "2026-10-12T09:30:10Z"}},
        {"artifact": ul, "match": {"id": "2"}, "expect": {"sender_id": None, "title": None, "chat": "chat-0001",
                                                          "timestamp": "2026-10-14T18:05:00Z"}},
    ])


if __name__ == "__main__":
    generate()
