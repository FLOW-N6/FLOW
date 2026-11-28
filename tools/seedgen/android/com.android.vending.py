"""Seed fixtures for com.android.vending (Play Store): library.db, localappstate.db, suggestions.db, frosting.db.

Columns after ALEAPP installedappsLibrary.py (:55-58), installedappsVending.py (:71-77),
googlePlaySearches.py (:64-70) and frosting.py (:45-54). E-mail columns are followed by multi-byte
integers in the fixture column order. All values synthetic.
"""

from _common import report, sqlite_fixture, unix_ms

PKG = "com.android.vending"
BASE = "data/data/com.android.vending/databases"
MAIL = "orin.vasko@example.org"

LIBRARY_SCHEMA = """
CREATE TABLE ownership (account TEXT, purchase_time INTEGER, library_id TEXT, backend INTEGER, doc_id TEXT,
  doc_type INTEGER, offer_type INTEGER, document_hash INTEGER, app_certificate_hash TEXT,
  PRIMARY KEY (account, library_id, backend, doc_id, doc_type, offer_type));
"""

APPSTATE_SCHEMA = """
CREATE TABLE appstate (package_name TEXT PRIMARY KEY, title TEXT, account TEXT, first_download_ms INTEGER,
  auto_update INTEGER, desired_version INTEGER, delivery_data TEXT, last_update_timestamp_ms INTEGER,
  install_reason TEXT);
"""

SUGGESTIONS_SCHEMA = """
CREATE TABLE suggestions (_id INTEGER PRIMARY KEY, display1 TEXT UNIQUE ON CONFLICT REPLACE, query TEXT, date LONG);
"""

FROSTING_SCHEMA = """
CREATE TABLE frosting (pk TEXT PRIMARY KEY, last_updated INTEGER, apk_path TEXT, frosting_info BLOB);
"""


def main() -> None:
    library = [
        dict(account=MAIL, purchase_time=unix_ms(1, 15, 11), library_id="3", backend=3, doc_id="org.example.lanterns",
             doc_type=1, offer_type=1),
        dict(account=MAIL, purchase_time=unix_ms(2, 2, 19, 30), library_id="3", backend=3, doc_id="net.example.tidecharts",
             doc_type=1, offer_type=1),
        dict(account=MAIL, purchase_time=unix_ms(3, 3, 7), library_id="3", backend=3, doc_id="com.example.chat",
             doc_type=1, offer_type=1),
    ]
    appstate = [
        dict(package_name="org.example.lanterns", title="Lantern Maker", account=MAIL, first_download_ms=unix_ms(1, 15, 11, 1),
             auto_update=1, desired_version=42, last_update_timestamp_ms=unix_ms(4, 2, 3)),
        dict(package_name="net.example.tidecharts", title="Tide Charts", account=MAIL, first_download_ms=unix_ms(2, 2, 19, 31),
             auto_update=0, desired_version=7, last_update_timestamp_ms=unix_ms(2, 2, 19, 31)),
        dict(package_name="com.example.chat", title="Example Chat", account=MAIL, first_download_ms=unix_ms(3, 3, 7, 1),
             auto_update=1, desired_version=1403002, last_update_timestamp_ms=unix_ms(5, 20, 4)),
    ]
    suggestions = [
        dict(display1="lantern maker", query="lantern maker", date=unix_ms(1, 15, 10, 58)),
        dict(display1="tide charts", query="tide", date=unix_ms(2, 2, 19, 28)),
        dict(display1="example chat", query="example ch", date=unix_ms(3, 3, 6, 59)),
    ]
    frosting = [
        dict(pk="org.example.lanterns", last_updated=unix_ms(4, 2, 3), apk_path="/data/app/~~seedA==/org.example.lanterns-1/base.apk"),
        dict(pk="net.example.tidecharts", last_updated=unix_ms(2, 2, 19, 31), apk_path="/data/app/~~seedB==/net.example.tidecharts-1/base.apk"),
        dict(pk="com.example.chat", last_updated=0, apk_path="/data/app/~~seedC==/com.example.chat-2/base.apk"),
    ]
    report([
        sqlite_fixture(PKG, f"{BASE}/library.db", LIBRARY_SCHEMA, {"ownership": library}),
        sqlite_fixture(PKG, f"{BASE}/localappstate.db", APPSTATE_SCHEMA, {"appstate": appstate}),
        sqlite_fixture(PKG, f"{BASE}/suggestions.db", SUGGESTIONS_SCHEMA, {"suggestions": suggestions}),
        sqlite_fixture(PKG, f"{BASE}/frosting.db", FROSTING_SCHEMA, {"frosting": frosting}),
    ])


if __name__ == "__main__":
    main()
