"""Seed fixture for com.android.providers.userdictionary: user_dict.db (table words). Synthetic values."""

from _common import report, sqlite_fixture

PKG = "com.android.providers.userdictionary"

SCHEMA = """
CREATE TABLE android_metadata (locale TEXT);
CREATE TABLE words (_id INTEGER PRIMARY KEY, word TEXT, frequency INTEGER, locale TEXT, appid INTEGER, shortcut TEXT);
"""


def main() -> None:
    rows = [
        dict(_id=1, word="Zelvoria", frequency=250, locale="en_US", appid=0, shortcut="zv"),
        dict(_id=2, word="quillpost", frequency=250, locale="en_US", appid=0, shortcut=None),
        dict(_id=3, word="Morrowfen", frequency=128, locale=None, appid=0, shortcut="mfn"),
    ]
    report([sqlite_fixture(PKG, "data/data/com.android.providers.userdictionary/databases/user_dict.db",
                           SCHEMA, {"words": rows})])


if __name__ == "__main__":
    main()
