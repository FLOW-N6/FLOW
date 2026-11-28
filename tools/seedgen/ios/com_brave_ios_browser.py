"""Brave (iOS) fixture: Library/Application Support/Brave.sqlite (Core Data)
as read by iLEAPP scripts/artifacts/brave.py (MIT)."""

from seedlib import UUID1, cocoa, sqlite_db, t

PACKAGES = ["com.brave.ios.browser"]

DDL = """
CREATE TABLE ZSESSIONWINDOW (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZINDEX INTEGER, ZWINDOWID BLOB);
CREATE TABLE ZSESSIONTAB (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZISPRIVATE INTEGER, ZISSELECTED INTEGER,
  ZSESSIONWINDOW INTEGER, ZLASTUPDATED TIMESTAMP, ZTITLE VARCHAR, ZURL VARCHAR, ZSCREENSHOTDATA BLOB, ZTABID BLOB);
CREATE TABLE ZRECENTLYCLOSED (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZHISTORYINDEX INTEGER,
  ZDATEADDED TIMESTAMP, ZTITLE VARCHAR, ZURL VARCHAR);
CREATE TABLE ZRECENTSEARCH (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZSEARCHTYPE INTEGER, ZDATEADDED TIMESTAMP,
  ZTEXT VARCHAR, ZWEBSITEURL VARCHAR);
CREATE TABLE ZBOOKMARK (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZISFAVORITE INTEGER, ZISFOLDER INTEGER,
  ZVISITS INTEGER, ZCREATED TIMESTAMP, ZLASTVISITED TIMESTAMP, ZTITLE VARCHAR, ZCUSTOMTITLE VARCHAR, ZURL VARCHAR);
"""


def uid(n: int) -> bytes:
    return bytes(15) + bytes([n])


def generate() -> None:
    tabs = [
        {"Z_PK": 1, "ZISPRIVATE": 0, "ZISSELECTED": 1, "ZSESSIONWINDOW": 1, "ZLASTUPDATED": cocoa(t(30, 10)), "ZTITLE": "Lighthouse tours",
         "ZURL": "https://www.example.org/lighthouse", "ZSCREENSHOTDATA": None, "ZTABID": uid(1)},
        {"Z_PK": 2, "ZISPRIVATE": 1, "ZISSELECTED": 0, "ZSESSIONWINDOW": 1, "ZLASTUPDATED": cocoa(t(30, 11)), "ZTITLE": "Weather",
         "ZURL": "https://weather.example.com/coast", "ZSCREENSHOTDATA": None, "ZTABID": uid(2)},
    ]
    closed = [{"Z_PK": 1, "ZHISTORYINDEX": 0, "ZDATEADDED": cocoa(t(30, 9)), "ZTITLE": "Bakery menu", "ZURL": "https://bakery.example.net/menu"},
              {"Z_PK": 2, "ZHISTORYINDEX": 1, "ZDATEADDED": cocoa(t(30, 9, 30)), "ZTITLE": "Bus lines", "ZURL": "https://transit.example.org/lines"}]
    searches = [{"Z_PK": 1, "ZSEARCHTYPE": 0, "ZDATEADDED": cocoa(t(30, 8)), "ZTEXT": "lighthouse opening hours", "ZWEBSITEURL": None},
                {"Z_PK": 2, "ZSEARCHTYPE": 1, "ZDATEADDED": cocoa(t(30, 8, 5)), "ZTEXT": None, "ZWEBSITEURL": "https://www.example.org/lighthouse"}]
    bms = [{"Z_PK": 1, "ZISFAVORITE": 1, "ZISFOLDER": 0, "ZVISITS": 3, "ZCREATED": cocoa(t(29, 18)), "ZLASTVISITED": cocoa(t(30, 10)),
            "ZTITLE": "Lighthouse tours", "ZCUSTOMTITLE": None, "ZURL": "https://www.example.org/lighthouse"},
           {"Z_PK": 2, "ZISFAVORITE": 0, "ZISFOLDER": 1, "ZVISITS": 0, "ZCREATED": cocoa(t(29, 18, 1)), "ZLASTVISITED": None,
            "ZTITLE": "Trips", "ZCUSTOMTITLE": None, "ZURL": None}]
    sqlite_db("com.brave.ios.browser", f"private/var/mobile/Containers/Data/Application/{UUID1}/Library/Application Support/Brave.sqlite", DDL, {
        "ZSESSIONWINDOW": [{"Z_PK": 1, "ZINDEX": 0, "ZWINDOWID": uid(9)}], "ZSESSIONTAB": tabs, "ZRECENTLYCLOSED": closed,
        "ZRECENTSEARCH": searches, "ZBOOKMARK": bms})
