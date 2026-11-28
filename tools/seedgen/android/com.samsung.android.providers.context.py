"""Seed fixture for com.samsung.android.providers.context: ContextLog.db (table use_app). Synthetic values."""

from _common import report, sqlite_fixture, unix_ms

PKG = "com.samsung.android.providers.context"

SCHEMA = """
CREATE TABLE android_metadata (locale TEXT);
CREATE TABLE use_app (_id INTEGER PRIMARY KEY AUTOINCREMENT, starttime INTEGER, stoptime INTEGER, time_zone TEXT,
  app_id TEXT, app_sub_id TEXT, duration INTEGER, launcher_type INTEGER);
"""


def main() -> None:
    def row(app, sub, h, m, secs):
        s = unix_ms(4, 6, h, m, 0)
        return dict(starttime=s, stoptime=s + secs * 1000, time_zone="UTC", app_id=app, app_sub_id=sub,
                    duration=secs * 1000, launcher_type=1)

    rows = [
        row("com.example.chat", "com.example.chat.MainActivity", 8, 1, 312),
        row("com.android.chrome", "org.chromium.chrome.browser.ChromeTabbedActivity", 8, 7, 95),
        row("com.example.camera", "com.example.camera.CaptureActivity", 10, 15, 48),
    ]
    rows.append(dict(starttime=0, stoptime=0, time_zone="UTC", app_id="com.example.mail", app_sub_id=None, duration=0))
    report([sqlite_fixture(PKG, f"data/data/{PKG}/databases/ContextLog.db", SCHEMA, {"use_app": rows})])


if __name__ == "__main__":
    main()
