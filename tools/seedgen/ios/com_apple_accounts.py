"""Accounts3.sqlite fixture. Columns as used by iLEAPP accountData.py (MIT) / Plaso ios_accounts.py."""

from seedlib import EMAILS, cocoa, sqlite_db, t

PACKAGES = ["com.apple.accounts"]

DDL = """
CREATE TABLE ZACCOUNTTYPE (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZACCOUNTTYPEDESCRIPTION VARCHAR, ZIDENTIFIER VARCHAR);
CREATE TABLE ZACCOUNT (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZACCOUNTTYPE INTEGER, ZDATE TIMESTAMP,
  ZACCOUNTDESCRIPTION VARCHAR, ZIDENTIFIER VARCHAR, ZOWNINGBUNDLEID VARCHAR, ZUSERNAME VARCHAR);
"""


def generate() -> None:
    sqlite_db("com.apple.accounts", "private/var/mobile/Library/Accounts/Accounts3.sqlite", DDL, {
        "ZACCOUNTTYPE": [
            {"Z_PK": 1, "Z_ENT": 2, "Z_OPT": 1, "ZACCOUNTTYPEDESCRIPTION": "iCloud", "ZIDENTIFIER": "com.apple.account.AppleAccount"},
            {"Z_PK": 2, "Z_ENT": 2, "Z_OPT": 1, "ZACCOUNTTYPEDESCRIPTION": "Game Center", "ZIDENTIFIER": "com.apple.account.GameCenter"},
        ],
        # ZUSERNAME is the last column, so no letters follow the e-mail in the stored record (PII gate).
        "ZACCOUNT": [
            {"Z_PK": 1, "Z_ENT": 1, "Z_OPT": 1, "ZACCOUNTTYPE": 1, "ZDATE": cocoa(t(2, 12, month=1)), "ZACCOUNTDESCRIPTION": "iCloud",
             "ZIDENTIFIER": "00000000-0000-4000-8000-000000000901", "ZOWNINGBUNDLEID": "com.apple.Preferences", "ZUSERNAME": EMAILS[0]},
            {"Z_PK": 2, "Z_ENT": 1, "Z_OPT": 1, "ZACCOUNTTYPE": 2, "ZDATE": cocoa(t(3, 12, month=1)), "ZACCOUNTDESCRIPTION": "Game Center",
             "ZIDENTIFIER": "00000000-0000-4000-8000-000000000902", "ZOWNINGBUNDLEID": "com.apple.gamecenter", "ZUSERNAME": "lanternkeeper"},
        ],
    })
