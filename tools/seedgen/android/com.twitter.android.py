"""Seed fixture for com.twitter.android: databases/<user id>-search.db (table search_queries).

Columns as read by ALEAPP scripts/artifacts/Twitter.py plus a type column. All values synthetic.
"""

from _common import report, sqlite_fixture, unix_ms

PKG = "com.twitter.android"
PATH = "data/data/com.twitter.android/databases/1500000000000000001-search.db"

SCHEMA = """
CREATE TABLE search_queries (_id INTEGER PRIMARY KEY, type INTEGER, name TEXT, query TEXT, query_id INTEGER,
  time INTEGER, latitude REAL, longitude REAL, radius TEXT, location TEXT, priority INTEGER, score REAL,
  user_search_suggestion TEXT, topic_search_suggestion TEXT);
"""


def main() -> None:
    rows = [
        dict(type=0, name="kite festival", query="kite festival", query_id=1001, time=unix_ms(10, 23, 12, 0),
             priority=0, score=0.0),
        dict(type=0, name="tide tables", query="tide tables", query_id=1002, time=unix_ms(10, 23, 12, 30),
             priority=0, score=0.0),
        dict(type=1, name="@quilla_m", query="quilla_m", query_id=1003, time=unix_ms(10, 24, 8, 15),
             priority=1, score=12.5, user_search_suggestion="quilla_m"),
        dict(type=2, name="near me", query="lanterns", query_id=1004, time=unix_ms(10, 24, 20, 0),
             latitude=0.25, longitude=0.75, radius="15km", location="Test Bay", priority=0, score=0.0),
    ]
    report([sqlite_fixture(PKG, PATH, SCHEMA, {"search_queries": rows})])


if __name__ == "__main__":
    main()
