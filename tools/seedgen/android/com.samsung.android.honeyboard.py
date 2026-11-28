"""Seed fixture for com.samsung.android.honeyboard: ClipItem.db (clip_table, newer schema with
caller_package_name/user_id/html/uri as read by ALEAPP samsung_honeyboard_clipboard.py). Synthetic values."""

from _common import report, sqlite_fixture, unix_ms

PKG = "com.samsung.android.honeyboard"

SCHEMA = """
CREATE TABLE android_metadata (locale TEXT);
CREATE TABLE clip_table (id INTEGER PRIMARY KEY AUTOINCREMENT, time_stamp INTEGER, type INTEGER, text TEXT,
  html TEXT, uri TEXT, caller_package_name TEXT, user_id INTEGER, is_protected INTEGER DEFAULT 0);
"""


def main() -> None:
    rows = [
        dict(time_stamp=unix_ms(4, 3, 11, 0, 0), type=1, text="Pier 4, gate B", html=None, uri=None,
             caller_package_name="com.example.chat", user_id=0),
        dict(time_stamp=unix_ms(4, 3, 11, 20, 0), type=3, text=None, html=None, uri="https://www.example.org/tickets/8812",
             caller_package_name="com.android.chrome", user_id=0),
        dict(time_stamp=unix_ms(4, 4, 9, 5, 0), type=4, text="Bold offer", html="<b>Bold offer</b>", uri=None,
             caller_package_name="com.example.mail", user_id=0),
    ]
    report([sqlite_fixture(PKG, f"data/user_de/0/{PKG}/databases/ClipItem.db", SCHEMA, {"clip_table": rows})])


if __name__ == "__main__":
    main()
