"""Fixtures for com.google.android.apps.nexuslauncher (Pixel Launcher): launcher_4_by_6.db.

Table favorites as created by AOSP Launcher3 (LauncherSettings.Favorites): apps, a folder with an app
inside, a widget and a deep shortcut on the home screen and in the hotseat. icon holds a tiny PNG for
one row (real launcher databases store icons for some items). All values synthetic.
"""

import struct
import zlib

from _common import report, sqlite_fixture, unix_ms

PKG = "com.google.android.apps.nexuslauncher"
DB = "data/data/com.google.android.apps.nexuslauncher/databases/launcher_4_by_6.db"

SCHEMA = """
CREATE TABLE favorites (_id INTEGER PRIMARY KEY, title TEXT, intent TEXT, container INTEGER, screen INTEGER, cellX INTEGER,
  cellY INTEGER, spanX INTEGER, spanY INTEGER, itemType INTEGER, appWidgetId INTEGER NOT NULL DEFAULT -1, icon BLOB,
  appWidgetProvider TEXT, modified INTEGER NOT NULL DEFAULT 0, restored INTEGER NOT NULL DEFAULT 0,
  profileId INTEGER DEFAULT 0, rank INTEGER NOT NULL DEFAULT 0, options INTEGER NOT NULL DEFAULT 0,
  appWidgetSource INTEGER NOT NULL DEFAULT -1);
"""


def png_1x1() -> bytes:
    def chunk(kind: bytes, data: bytes) -> bytes:
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF)
    ihdr = struct.pack(">IIBBBBB", 1, 1, 8, 2, 0, 0, 0)
    idat = zlib.compress(b"\x00\x30\x60\x90", 9)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", idat) + chunk(b"IEND", b"")


def app_intent(component: str) -> str:
    return ("#Intent;action=android.intent.action.MAIN;category=android.intent.category.LAUNCHER;"
            f"launchFlags=0x10200000;component={component};end")


def main() -> None:
    base = dict(appWidgetId=-1, icon=None, appWidgetProvider=None, restored=0, profileId=0, rank=0, options=0,
                appWidgetSource=-1)
    rows = [
        dict(base, _id=1, title="Example Chat", intent=app_intent("com.example.chat/.MainActivity"), container=-101,
             screen=0, cellX=0, cellY=0, spanX=1, spanY=1, itemType=0, modified=unix_ms(3, 1, 10, 0, 0)),
        dict(base, _id=2, title="Example Maps", intent=app_intent("com.example.maps/com.example.maps.Launch"),
             container=-100, screen=1, cellX=2, cellY=3, spanX=1, spanY=1, itemType=0, modified=unix_ms(3, 2, 18, 30, 0),
             icon=png_1x1()),
        dict(base, _id=3, title="Tools", intent=None, container=-100, screen=0, cellX=1, cellY=4, spanX=1, spanY=1,
             itemType=2, modified=unix_ms(3, 3, 9, 15, 0)),
        dict(base, _id=4, title="Seed Notes", intent=app_intent("com.example.notes/.NotesActivity"), container=3,
             screen=0, cellX=0, cellY=0, spanX=1, spanY=1, itemType=0, rank=1, modified=unix_ms(3, 3, 9, 16, 0)),
        dict(base, _id=5, title=None, intent=None, container=-100, screen=0, cellX=0, cellY=0, spanX=4, spanY=1,
             itemType=4, appWidgetId=7, appWidgetProvider="com.example.weather/com.example.weather.WidgetProvider",
             modified=0),
        dict(base, _id=6, title="New message",
             intent="#Intent;action=android.intent.action.MAIN;category=com.android.launcher3.DEEP_SHORTCUT;"
                    "launchFlags=0x10200000;package=com.example.chat;component=com.example.chat/.MainActivity;"
                    "S.shortcut_id=compose;end",
             container=-100, screen=2, cellX=3, cellY=0, spanX=1, spanY=1, itemType=6, modified=unix_ms(3, 4, 20, 0, 0)),
    ]
    report([sqlite_fixture(PKG, DB, SCHEMA, {"favorites": rows})])


if __name__ == "__main__":
    main()
