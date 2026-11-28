"""AddressBook.sqlitedb fixture. Tables/columns as used by iLEAPP scripts/artifacts/addressBook.py (MIT)."""

from seedlib import EMAILS, FIRST, LAST, PHONES, cocoa, sqlite_db, t

PACKAGES = ["com.apple.MobileAddressBook"]

DDL = """
CREATE TABLE ABStore (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, Name TEXT, Type INTEGER);
CREATE TABLE ABPerson (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, First TEXT, Last TEXT, Middle TEXT, FirstPhonetic TEXT,
  MiddlePhonetic TEXT, LastPhonetic TEXT, Organization TEXT, Department TEXT, Note TEXT, Kind INTEGER, Birthday TEXT,
  JobTitle TEXT, Nickname TEXT, Prefix TEXT, Suffix TEXT, CreationDate INTEGER, ModificationDate INTEGER,
  DisplayName TEXT, StoreID INTEGER);
CREATE TABLE ABMultiValue (UID INTEGER PRIMARY KEY, record_id INTEGER, property INTEGER, identifier INTEGER, label INTEGER, value TEXT);
CREATE TABLE ABMultiValueLabel (value TEXT, UNIQUE(value));
CREATE TABLE ABGroup (ROWID INTEGER PRIMARY KEY AUTOINCREMENT, Name TEXT, StoreID INTEGER);
CREATE TABLE ABGroupMembers (UID INTEGER PRIMARY KEY, group_id INTEGER, member_type INTEGER, member_id INTEGER);
"""


def generate() -> None:
    people, mv = [], []
    uid = 1
    for i in range(4):
        people.append({"ROWID": i + 1, "First": FIRST[i], "Last": LAST[i], "Middle": None, "Organization": "Copperleaf Guild" if i % 2 else None,
                       "Department": None, "Note": "met at the harbour fair" if i == 0 else None, "Kind": 0, "JobTitle": "Cartographer" if i == 1 else None,
                       "Nickname": None, "Prefix": None, "Suffix": None, "CreationDate": int(cocoa(t(1 + i, 10))),
                       "ModificationDate": int(cocoa(t(10 + i, 10))), "DisplayName": None, "StoreID": 1})
        mv.append({"UID": uid, "record_id": i + 1, "property": 3, "identifier": 0, "label": 1, "value": PHONES[i]}); uid += 1
        # label 2 is stored after the e-mail; the value column is last, so no letters follow it in the record.
        mv.append({"UID": uid, "record_id": i + 1, "property": 4, "identifier": 0, "label": 2, "value": EMAILS[i]}); uid += 1
    mv.append({"UID": uid, "record_id": 2, "property": 22, "identifier": 0, "label": 3, "value": "https://maps.example.org/guild"})
    sqlite_db("com.apple.MobileAddressBook", "private/var/mobile/Library/AddressBook/AddressBook.sqlitedb", DDL, {
        "ABStore": [{"ROWID": 1, "Name": "Local", "Type": 0}],
        "ABPerson": people,
        "ABMultiValue": mv,
        "ABMultiValueLabel": [{"value": "_$!<Mobile>!$_"}, {"value": "_$!<Home>!$_"}, {"value": "_$!<HomePage>!$_"}],
        "ABGroup": [{"ROWID": 1, "Name": "Harbour Crew", "StoreID": 1}],
        "ABGroupMembers": [{"UID": 1, "group_id": 1, "member_type": 0, "member_id": 1}, {"UID": 2, "group_id": 1, "member_type": 0, "member_id": 3}],
    })
