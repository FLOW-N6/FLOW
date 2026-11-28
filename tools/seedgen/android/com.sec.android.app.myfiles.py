"""Seed fixture for com.sec.android.app.myfiles: MyFiles.db (download_history, recent_files; m-prefixed schema
as read by ALEAPP smyFiles.py). Synthetic values."""

from _common import report, sqlite_fixture, unix_ms

PKG = "com.sec.android.app.myfiles"

COLS = """(_id INTEGER PRIMARY KEY AUTOINCREMENT, mDate INTEGER, mName TEXT, mFullPath TEXT, mSize INTEGER,
  mIsHidden INTEGER DEFAULT 0, mTrashed INTEGER DEFAULT 0, _source TEXT, _description TEXT, _from_s_browser INTEGER DEFAULT 0)"""

SCHEMA = f"""
CREATE TABLE android_metadata (locale TEXT);
CREATE TABLE download_history {COLS};
CREATE TABLE recent_files {COLS};
"""


def main() -> None:
    sd = "/storage/emulated/0"
    dl = [
        dict(mDate=unix_ms(5, 3, 10, 14, 0), mName="lantern-v2.pdf", mFullPath=f"{sd}/Download/lantern-v2.pdf", mSize=482113,
             _source="https://files.example.org/manuals/lantern-v2.pdf", _description="files.example.org", _from_s_browser=1),
        dict(mDate=unix_ms(5, 4, 16, 2, 30), mName="tidepool.jpg", mFullPath=f"{sd}/Download/tidepool.jpg", mSize=91822,
             _source="https://cdn.example.net/media/tidepool.jpg", _description="cdn.example.net", _from_s_browser=0),
        dict(mDate=unix_ms(5, 6, 22, 45, 10), mName="release-7.apk", mFullPath=f"{sd}/Download/release-7.apk", mSize=20971520,
             mTrashed=1, _source="https://updates.example.com/app/release-7.apk", _description="updates.example.com"),
    ]
    recent = [
        dict(mDate=unix_ms(5, 7, 8, 0, 0), mName="lantern-v2.pdf", mFullPath=f"{sd}/Download/lantern-v2.pdf", mSize=482113),
        dict(mDate=unix_ms(5, 7, 8, 3, 0), mName="IMG_20260412_101500.jpg", mFullPath=f"{sd}/DCIM/Camera/IMG_20260412_101500.jpg",
             mSize=2811422),
        dict(mDate=unix_ms(5, 8, 20, 31, 7), mName=".nomedia", mFullPath=f"{sd}/Pictures/.nomedia", mSize=0, mIsHidden=1),
    ]
    report([sqlite_fixture(PKG, f"data/data/{PKG}/databases/MyFiles.db", SCHEMA,
                           {"download_history": dl, "recent_files": recent})])


if __name__ == "__main__":
    main()
