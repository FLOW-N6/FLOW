#!/usr/bin/env python3
"""Synthetic Skype Classic database (main.db) for windows/com.skype.skype (ADR 0049).
Usage: make_skype_fixtures.py <catalog-dir>

Tables and column names as in the real main.db of Skype 6/7 (only the columns read):
Accounts, Contacts, Conversations, Messages, Calls, CallMembers, Transfers. Values made up
(quorvin, lantern.keeper). Writes fixture and ground truth.
"""
import json
import sqlite3
import sys
from datetime import datetime, timezone
from pathlib import Path

ME = "live:quorvin"
PEER = "live:lantern.keeper"


def ts(iso):
    return int(datetime.fromisoformat(iso).replace(tzinfo=timezone.utc).timestamp())


DDL = """
CREATE TABLE Accounts (id INTEGER NOT NULL PRIMARY KEY, status INTEGER, type INTEGER, skypename TEXT,
  fullname TEXT, birthday INTEGER, gender INTEGER, country TEXT, province TEXT, city TEXT, phone_home TEXT,
  phone_office TEXT, phone_mobile TEXT, emails TEXT, homepage TEXT, about TEXT, profile_timestamp INTEGER,
  displayname TEXT, mood_text TEXT, given_displayname TEXT, lastonline_timestamp INTEGER);
CREATE TABLE Contacts (id INTEGER NOT NULL PRIMARY KEY, type INTEGER, skypename TEXT, fullname TEXT,
  birthday INTEGER, gender INTEGER, country TEXT, province TEXT, city TEXT, phone_home TEXT, phone_office TEXT,
  phone_mobile TEXT, emails TEXT, homepage TEXT, about TEXT, mood_text TEXT, profile_timestamp INTEGER,
  lastonline_timestamp INTEGER, displayname TEXT, given_displayname TEXT, pstnnumber TEXT);
CREATE TABLE Conversations (id INTEGER NOT NULL PRIMARY KEY, identity TEXT, type INTEGER,
  given_displayname TEXT, displayname TEXT, last_activity_timestamp INTEGER, creation_timestamp INTEGER);
CREATE TABLE Messages (id INTEGER NOT NULL PRIMARY KEY, convo_id INTEGER, chatname TEXT, author TEXT,
  from_dispname TEXT, dialog_partner TEXT, timestamp INTEGER, type INTEGER, edited_timestamp INTEGER,
  body_xml TEXT);
CREATE TABLE Calls (id INTEGER NOT NULL PRIMARY KEY, begin_timestamp INTEGER, host_identity TEXT,
  duration INTEGER, name TEXT, is_incoming INTEGER, is_conference INTEGER, start_timestamp INTEGER,
  status INTEGER, partner_handle TEXT, partner_dispname TEXT, type INTEGER, conv_dbid INTEGER);
CREATE TABLE CallMembers (id INTEGER NOT NULL PRIMARY KEY, identity TEXT, dispname TEXT,
  call_duration INTEGER, type INTEGER, status INTEGER, start_timestamp INTEGER, is_conference INTEGER,
  country TEXT, creation_timestamp INTEGER, call_db_id INTEGER);
CREATE TABLE Transfers (id INTEGER NOT NULL PRIMARY KEY, type INTEGER, partner_handle TEXT,
  partner_dispname TEXT, status INTEGER, starttime INTEGER, finishtime INTEGER, filepath TEXT,
  filename TEXT, filesize TEXT, convo_id INTEGER);
"""


def main():
    cat = Path(sys.argv[1])
    out = cat / "fixtures/com.skype.skype/seed/Users/quorvin/AppData/Roaming/Skype/live#3aquorvin/main.db"
    out.parent.mkdir(parents=True, exist_ok=True)
    if out.exists():
        out.unlink()
    db = sqlite3.connect(out)
    db.executescript(DDL)
    # The neighbouring values of the e-mail column end/start with brackets so that the PII guard
    # recognises the address as example.invalid (values lie directly after each other in the SQLite record).
    db.execute("INSERT INTO Accounts (id, skypename, fullname, emails, homepage, city, country, profile_timestamp,"
               " mood_text) VALUES (1, ?, 'Quorvin Kite', 'quorvin@example.invalid', '(none)', 'Lantern Bay (zz)',"
               " 'zz', ?, 'tides')",
               (ME, ts("2026-10-01T08:00:00")))
    db.executemany("INSERT INTO Contacts (id, type, skypename, fullname, displayname, city, country, emails,"
                   " homepage, profile_timestamp, lastonline_timestamp) VALUES (?,?,?,?,?,?,?,?,?,?,?)", [
                       (1, 1, ME, "Quorvin Kite", "Quorvin Kite", "Lantern Bay (zz)", "zz", None, None, None, None),
                       (2, 1, PEER, "Lantern Keeper", "Lantern Keeper", "Harbour Point (zz)", "zz",
                        "keeper@example.invalid", "(none)", ts("2026-10-02T09:00:00"), ts("2026-10-19T08:30:00")),
                   ])
    # Phone contact without Skype name (number only, test prefix +999).
    db.execute("INSERT INTO Contacts (id, type, skypename, fullname, displayname, pstnnumber)"
               " VALUES (3, 2, NULL, NULL, 'Harbour Office', '+99955550142')")
    db.execute("INSERT INTO Conversations (id, identity, type, displayname, creation_timestamp,"
               " last_activity_timestamp) VALUES (1, ?, 1, 'Lantern Keeper', ?, ?)",
               (PEER, ts("2026-10-18T19:13:00"), ts("2026-10-18T19:20:19")))
    db.executemany("INSERT INTO Messages (id, convo_id, chatname, author, from_dispname, dialog_partner,"
                   " timestamp, type, body_xml) VALUES (?,?,?,?,?,?,?,?,?)", [
                       (1, 1, "#quorvin/$keeper", ME, "Quorvin Kite", None, ts("2026-10-18T19:13:43"), 50,
                        "Hi Lantern Keeper, I&apos;d like to add you as a contact."),
                       (2, 1, "#quorvin/$keeper", ME, "Quorvin Kite", PEER, ts("2026-10-18T19:15:27"), 61,
                        "Did you bring the brass lantern?"),
                       (3, 1, "#quorvin/$keeper", PEER, "Lantern Keeper", None, ts("2026-10-18T19:16:08"), 61,
                        "Yes &amp; the spare wick"),
                   ])
    db.execute("INSERT INTO Calls (id, begin_timestamp, host_identity, duration, name, is_incoming,"
               " is_conference, conv_dbid) VALUES (1, ?, ?, 95, 'Lantern Keeper', 1, 0, 1)",
               (ts("2026-10-18T20:00:00"), PEER))
    db.execute("INSERT INTO CallMembers (id, identity, dispname, call_duration, type, status, start_timestamp,"
               " call_db_id) VALUES (1, ?, 'Lantern Keeper', 95, 1, 13, ?, 1)", (PEER, ts("2026-10-18T20:00:02")))
    db.execute("INSERT INTO Transfers (id, type, partner_handle, partner_dispname, status, starttime, finishtime,"
               " filepath, filename, filesize, convo_id) VALUES (1, 2, ?, 'Lantern Keeper', 8, ?, ?,"
               " 'C:\\Users\\quorvin\\Documents\\tides.xlsx', 'tides.xlsx', '48213', 1)",
               (PEER, ts("2026-10-18T20:05:00"), ts("2026-10-18T20:05:04")))
    db.commit()
    db.execute("VACUUM")
    db.close()
    print("wrote", out)

    a = "windows/com.skype.skype/"
    truth = [
        {"artifact": a + "messages", "match": {"id": 2},
         "expect": {"body": "Did you bring the brass lantern?", "direction": "Outgoing", "thread": PEER,
                    "sender": ME, "timestamp": "2026-10-18T19:15:27Z", "type": "text"}},
        {"artifact": a + "messages", "match": {"id": 3},
         "expect": {"body": "Yes & the spare wick", "direction": "Incoming", "sender": PEER}},
        {"artifact": a + "messages", "match": {"id": 1},
         "expect": {"body": "Hi Lantern Keeper, I'd like to add you as a contact.", "type": "contact_request"}},
        {"artifact": a + "contacts", "match": {"skypename": PEER},
         "expect": {"fullname": "Lantern Keeper", "city": "Harbour Point (zz)", "emails": "keeper@example.invalid",
                    "last_online": "2026-10-19T08:30:00Z"}},
        {"artifact": a + "contacts", "match": {"contact_id": 3},
         "expect": {"skypename": None, "displayname": "Harbour Office", "phone_number": "+99955550142"}},
        {"artifact": a + "calls", "match": {"call_id": 1},
         "expect": {"direction": "Incoming", "duration_s": 95, "participant": PEER,
                    "timestamp": "2026-10-18T20:00:00Z"}},
        {"artifact": a + "file_transfers", "match": {"id": 1},
         "expect": {"direction": "Outgoing", "filename": "tides.xlsx", "status": "completed",
                    "partner": PEER, "filesize": 48213}},
        {"artifact": a + "account", "match": {"skypename": ME},
         "expect": {"fullname": "Quorvin Kite", "emails": "quorvin@example.invalid"}},
    ]
    td = cat / "truth/com.skype.skype/seed"
    td.mkdir(parents=True, exist_ok=True)
    with (td / "truth.jsonl").open("w") as f:
        for t in truth:
            t["origin"] = "synthesized"
            f.write(json.dumps(t, ensure_ascii=False) + "\n")
    print("wrote", td / "truth.jsonl")


if __name__ == "__main__":
    main()
