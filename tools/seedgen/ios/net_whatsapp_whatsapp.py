"""WhatsApp (iOS) fixtures: ChatStorage.sqlite, ContactsV2.sqlite, CallHistory.sqlite.
Tables/columns as used by iLEAPP scripts/artifacts/whatsApp.py (MIT)."""

import json

from seedlib import CATALOG, COORDS, NAMES, PHONES, SEED, UUID1, cocoa, sqlite_db, t

PACKAGES = ["net.whatsapp.WhatsApp"]
PKG = "net.whatsapp.WhatsApp"
# JIDs are user@domain strings; the PII gate treats any such string as an e-mail address, so the
# fixture uses RFC 6761 test domains (s.whatsapp.test, g.us.test) instead of s.whatsapp.net / g.us.
# JID columns are each followed by a digit-leading or integer column for the same reason (the gate's
# domain scan runs into adjacent SQLite record bytes).
BASE = f"private/var/mobile/Containers/Shared/AppGroup/{UUID1}"


def jid(i: int) -> str:
    return PHONES[i].lstrip("+") + "@s.whatsapp.test"


CHAT_DDL = """
CREATE TABLE ZWACHATSESSION (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZSESSIONTYPE INTEGER,
  ZLASTMESSAGEDATE TIMESTAMP, ZPARTNERNAME VARCHAR, ZCONTACTJID VARCHAR, ZUNREADCOUNT INTEGER DEFAULT 0);
CREATE TABLE ZWAMESSAGE (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZISFROMME INTEGER, ZMESSAGETYPE INTEGER,
  ZSTARRED INTEGER, ZCHATSESSION INTEGER, ZGROUPMEMBER INTEGER, ZMEDIAITEM INTEGER, ZMESSAGEDATE TIMESTAMP, ZSENTDATE TIMESTAMP,
  ZTEXT VARCHAR, ZFROMJID VARCHAR, ZSTANZAID VARCHAR, ZPUSHNAME VARCHAR, ZTOJID VARCHAR, ZSORT INTEGER DEFAULT 1);
CREATE TABLE ZWAMEDIAITEM (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZMESSAGE INTEGER, ZMOVIEDURATION INTEGER, ZLATITUDE FLOAT,
  ZLONGITUDE FLOAT, ZFILESIZE INTEGER, ZMEDIALOCALPATH VARCHAR, ZTITLE VARCHAR, ZVCARDNAME VARCHAR, ZVCARDSTRING VARCHAR, ZXMPPTHUMBPATH VARCHAR, ZMETADATA BLOB);
CREATE TABLE ZWAGROUPMEMBER (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZCONTACTABID INTEGER, ZISACTIVE INTEGER, ZISADMIN INTEGER,
  ZSENDERKEYSENT INTEGER, ZCHATSESSION INTEGER, ZRECENTGROUPCHAT INTEGER, ZCONTACTIDENTIFIER VARCHAR, ZCONTACTNAME VARCHAR,
  ZFIRSTNAME VARCHAR, ZMEMBERJID VARCHAR);
"""

CONTACTS_DDL = """
CREATE TABLE ZWAADDRESSBOOKCONTACT (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZABOUTTIMESTAMP TIMESTAMP,
  ZIDENTIFIER VARCHAR, ZPHONENUMBERLABEL VARCHAR, ZFULLNAME VARCHAR, ZABOUTTEXT VARCHAR, ZWHATSAPPID VARCHAR,
  ZPHONENUMBER VARCHAR);
"""

CALLS_DDL = """
CREATE TABLE ZWAAGGREGATECALLEVENT (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZINCOMING INTEGER,
  ZMISSED INTEGER, ZVIDEO INTEGER, ZMISSEDREASON INTEGER);
CREATE TABLE ZWACDCALLEVENT (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZOUTCOME INTEGER, Z1CALLEVENTS INTEGER,
  ZDATE TIMESTAMP, ZDURATION FLOAT, ZCALLIDSTRING VARCHAR, ZGROUPCALLCREATORUSERJIDSTRING VARCHAR);
CREATE TABLE ZWACDCALLEVENTPARTICIPANT (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, Z1PARTICIPANTS INTEGER,
  ZJIDSTRING VARCHAR);
"""


def generate() -> None:
    sessions = [
        {"Z_PK": 1, "ZSESSIONTYPE": 0, "ZLASTMESSAGEDATE": cocoa(t(5, 10, 5)), "ZCONTACTJID": jid(0), "ZPARTNERNAME": NAMES[0], "ZUNREADCOUNT": 33},
        {"Z_PK": 2, "ZSESSIONTYPE": 1, "ZLASTMESSAGEDATE": cocoa(t(6, 20, 0)), "ZCONTACTJID": "120363000000000001@g.us.test", "ZPARTNERNAME": "Harbor Crew", "ZUNREADCOUNT": 34},
    ]
    msgs = [
        (1, 1, 0, 0, jid(0), None, "Did the ferry leave?", t(5, 10, 0)),
        (2, 1, 1, 0, None, jid(0), "Not yet, ten minutes.", t(5, 10, 5)),
        (3, 2, 0, 1, jid(1), None, None, t(6, 19, 0)),
        (4, 2, 0, 5, jid(2), None, None, t(6, 19, 30)),
        (5, 2, 1, 0, None, "120363000000000001@g.us.test", "On my way.", t(6, 20, 0)),
    ]
    rows, media = [], []
    for pk, chat, me, mtype, frm, to, text, when in msgs:
        rows.append({"Z_PK": pk, "Z_ENT": 9, "Z_OPT": 1, "ZISFROMME": me, "ZMESSAGETYPE": mtype, "ZSTARRED": 1 if pk == 2 else 0,
                     "ZCHATSESSION": chat, "ZMEDIAITEM": None, "ZMESSAGEDATE": cocoa(when), "ZFROMJID": frm, "ZTOJID": to,
                     "ZTEXT": text, "ZSTANZAID": f"3A00000000000000000{pk}", "ZSORT": 33 + pk,
                     # v2 columns: group sender (ZWAGROUPMEMBER), send time, sender push name
                     "ZGROUPMEMBER": {3: 1, 4: 2}.get(pk), "ZSENTDATE": cocoa(when) - 2 if not me else None,
                     "ZPUSHNAME": {1: "Quorvin", 3: "Ylsabet", 4: "Taddeo"}.get(pk)})
    media.append({"Z_PK": 1, "ZMESSAGE": 3, "ZLATITUDE": 0.0, "ZLONGITUDE": 0.0, "ZFILESIZE": 2048,
                  "ZMEDIALOCALPATH": "Media/120363000000000001@g.us.test/0/1/00000000-0000-4000-8000-000000000301.jpg",
                  "ZXMPPTHUMBPATH": "Media/120363000000000001@g.us.test/0/1/00000000-0000-4000-8000-000000000301.thumb", "ZMETADATA": None,
                  "ZTITLE": "Pier at low tide", "ZMOVIEDURATION": 0, "ZVCARDSTRING": "image/jpeg",
                  "ZVCARDNAME": "c3ludGhldGljLWhhc2gtMDAwMDAwMDAwMDAwMDAwMDE="})
    media.append({"Z_PK": 2, "ZMESSAGE": 4, "ZLATITUDE": COORDS[0][0], "ZLONGITUDE": COORDS[0][1], "ZFILESIZE": 0,
                  "ZMEDIALOCALPATH": None, "ZXMPPTHUMBPATH": None, "ZMETADATA": None})
    rows[2]["ZMEDIAITEM"] = 1
    rows[3]["ZMEDIAITEM"] = 2
    members = [{"Z_PK": 1, "ZCHATSESSION": 2, "ZISACTIVE": 1, "ZISADMIN": 1, "ZCONTACTNAME": NAMES[1], "ZFIRSTNAME": None, "ZMEMBERJID": jid(1),
                "ZCONTACTIDENTIFIER": None},
               {"Z_PK": 2, "ZCHATSESSION": 2, "ZISACTIVE": 1, "ZISADMIN": 0, "ZCONTACTNAME": NAMES[2], "ZFIRSTNAME": None, "ZMEMBERJID": jid(2),
                "ZCONTACTIDENTIFIER": None}]
    sqlite_db(PKG, f"{BASE}/ChatStorage.sqlite", CHAT_DDL, {"ZWACHATSESSION": sessions, "ZWAMESSAGE": rows, "ZWAMEDIAITEM": media,
                                                           "ZWAGROUPMEMBER": members})
    _message_value_checks()
    generate_v26()

    contacts = []
    for i in range(3):
        contacts.append({"Z_PK": i + 1, "ZABOUTTIMESTAMP": cocoa(t(1 + i, 8)) if i != 2 else None,
                         "ZIDENTIFIER": f"00000000-0000-4000-8000-00000000040{i}:ABPerson", "ZPHONENUMBERLABEL": "_$!<Mobile>!$_",
                         "ZFULLNAME": NAMES[i], "ZABOUTTEXT": "Hey there! I am using WhatsApp." if i != 1 else "Out sailing",
                         "ZWHATSAPPID": jid(i), "ZPHONENUMBER": PHONES[i]})
    sqlite_db(PKG, f"{BASE}/ContactsV2.sqlite", CONTACTS_DDL, {"ZWAADDRESSBOOKCONTACT": contacts})

    sqlite_db(PKG, f"{BASE}/CallHistory.sqlite", CALLS_DDL, {
        "ZWAAGGREGATECALLEVENT": [{"Z_PK": 1, "ZINCOMING": 1, "ZMISSED": 0, "ZVIDEO": 0, "ZMISSEDREASON": None},
                                  {"Z_PK": 2, "ZINCOMING": 0, "ZMISSED": 1, "ZVIDEO": 1, "ZMISSEDREASON": 1}],
        "ZWACDCALLEVENT": [
            {"Z_PK": 1, "ZOUTCOME": 0, "Z1CALLEVENTS": 1, "ZDATE": cocoa(t(7, 9, 0)), "ZDURATION": 125.0,
             "ZCALLIDSTRING": "00000000000000000000000000000001", "ZGROUPCALLCREATORUSERJIDSTRING": jid(0)},
            {"Z_PK": 2, "ZOUTCOME": 1, "Z1CALLEVENTS": 2, "ZDATE": cocoa(t(8, 21, 30)), "ZDURATION": 0.0,
             "ZCALLIDSTRING": "00000000000000000000000000000002", "ZGROUPCALLCREATORUSERJIDSTRING": None},
        ],
        "ZWACDCALLEVENTPARTICIPANT": [{"Z_PK": 1, "Z1PARTICIPANTS": 1, "ZJIDSTRING": jid(0)},
                                      {"Z_PK": 2, "Z1PARTICIPANTS": 2, "ZJIDSTRING": jid(1)},
                                      {"Z_PK": 3, "Z1PARTICIPANTS": 2, "ZJIDSTRING": jid(2)}],
    })


def _message_value_checks() -> None:
    """Synthesized value checks for messages v2 (group sender, push name, send time, caption) in the seed truth file.

    write_truth() (run_all) regenerates only the `origin: seed` type lines and keeps these.
    """
    aid = "ios/net.whatsapp.WhatsApp/messages"
    lines = [
        {"artifact": aid, "match": {"id": 3}, "expect": {"sender_id": jid(1), "group_member_jid": jid(1), "group_member_name": NAMES[1],
                                                         "push_name": "Ylsabet", "media_title": "Pier at low tide", "file_size": 2048,
                                                         "mime_type": "image/jpeg", "media_hash": "c3ludGhldGljLWhhc2gtMDAwMDAwMDAwMDAwMDAwMDE=",
                                                         "vcard_name": None,
                                                         "direction": "incoming", "sent": "2026-03-06T18:59:58Z"}},
        {"artifact": aid, "match": {"id": 1}, "expect": {"sender_id": jid(0), "group_member_jid": None, "push_name": "Quorvin",
                                                         "direction": "incoming"}},
        {"artifact": aid, "match": {"id": 5}, "expect": {"sender_id": None, "direction": "outgoing", "sent": None, "body": "On my way."}},
    ]
    p = CATALOG / "truth" / PKG / SEED / "truth.jsonl"
    p.parent.mkdir(parents=True, exist_ok=True)
    kept = []
    if p.exists():
        for line in p.read_text(encoding="utf-8").splitlines():
            e = json.loads(line) if line.strip() else None
            if e and not (e.get("artifact") == aid and e.get("origin") == "synthesized"):
                kept.append(line)
    new = [json.dumps({**ln, "origin": "synthesized"}, ensure_ascii=False) for ln in lines]
    p.write_text("".join(x + "\n" for x in kept + new), encoding="utf-8")


# --- iOS 26.3 (status: tested; value checks in truth/net.whatsapp.WhatsApp/26.3) -----------------------------------
# Structures from `flowN6 inspect` of a real AppGroup container: ChatStorage.sqlite ZWAGROUPMEMBER/ZWACHATSESSION,
# BackedUpStorageDB/BackedUpStorageDatabase.sqlite profile_push_name.

V26 = "26.3"
BASE26 = "private/var/mobile/Containers/Shared/AppGroup/00000000-0000-4000-8000-000000000061"

GROUP_DDL = """
CREATE TABLE ZWACHATSESSION (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZARCHIVED INTEGER, ZSESSIONTYPE INTEGER,
  ZUNREADCOUNT INTEGER, ZGROUPINFO INTEGER, ZLASTMESSAGEDATE TIMESTAMP, ZCONTACTJID VARCHAR, ZPARTNERNAME VARCHAR);
CREATE TABLE ZWAGROUPMEMBER (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZCONTACTABID INTEGER, ZISACTIVE INTEGER, ZISADMIN INTEGER,
  ZSENDERKEYSENT INTEGER, ZCHATSESSION INTEGER, ZRECENTGROUPCHAT INTEGER, ZCONTACTIDENTIFIER VARCHAR, ZCONTACTNAME VARCHAR,
  ZFIRSTNAME VARCHAR, ZMEMBERJID VARCHAR);
"""

PUSH_DDL = """
CREATE TABLE CQLBackedUpStorageDatabaseSchemaUpgrader_cql_schema_facets( facet TEXT NOT NULL PRIMARY KEY, version LONG_INT NOT NULL );
CREATE TABLE profile_push_name( pk INTEGER PRIMARY KEY AUTOINCREMENT, jid TEXT NOT NULL UNIQUE, push_name TEXT NOT NULL );
"""


def generate_v26() -> None:
    from seedlib import sqlite_db_v, write_synth_truth

    group = "120363000000000077@g.us.test"
    sqlite_db_v(PKG, V26, f"{BASE26}/ChatStorage.sqlite", GROUP_DDL, {
        "ZWACHATSESSION": [{"Z_PK": 1, "ZARCHIVED": 0, "ZSESSIONTYPE": 1, "ZUNREADCOUNT": 0, "ZLASTMESSAGEDATE": cocoa(t(3, 18, 0, month=10)),
                            "ZCONTACTJID": group, "ZPARTNERNAME": "Lantern Club"}],
        "ZWAGROUPMEMBER": [
            {"Z_PK": 1, "ZCHATSESSION": 1, "ZISACTIVE": 1, "ZISADMIN": 1, "ZSENDERKEYSENT": 1, "ZCONTACTNAME": NAMES[3], "ZFIRSTNAME": None,
             "ZMEMBERJID": jid(3), "ZCONTACTIDENTIFIER": None},
            {"Z_PK": 2, "ZCHATSESSION": 1, "ZISACTIVE": 0, "ZISADMIN": 0, "ZSENDERKEYSENT": 0, "ZCONTACTNAME": None, "ZFIRSTNAME": "Kestrin",
             "ZMEMBERJID": jid(4), "ZCONTACTIDENTIFIER": None},
        ]})
    sqlite_db_v(PKG, V26, f"{BASE26}/BackedUpStorageDB/BackedUpStorageDatabase.sqlite", PUSH_DDL, {
        "CQLBackedUpStorageDatabaseSchemaUpgrader_cql_schema_facets": [{"facet": "profile_push_name", "version": 1}],
        "profile_push_name": [{"pk": 1, "jid": jid(3), "push_name": "Orsolya B."}, {"pk": 2, "jid": jid(4), "push_name": "Kes"}]})
    gm, pn = "ios/net.whatsapp.WhatsApp/group_members", "ios/net.whatsapp.WhatsApp/push_names"
    write_synth_truth(PKG, V26, [gm, pn], [
        {"artifact": gm, "match": {"id": "1"}, "expect": {"member_jid": jid(3), "name": NAMES[3], "first_name": None, "admin": True,
                                                         "active": True, "chat": group, "chat_name": "Lantern Club"}},
        {"artifact": gm, "match": {"id": "2"}, "expect": {"member_jid": jid(4), "name": None, "first_name": "Kestrin", "admin": False,
                                                         "active": False}},
        {"artifact": pn, "match": {"jid": jid(3)}, "expect": {"push_name": "Orsolya B."}},
        {"artifact": pn, "match": {"jid": jid(4)}, "expect": {"push_name": "Kes"}},
    ])
