"""Seed fixture for com.android.providers.calendar: calendar.db (Events, Calendars).

Columns after ALEAPP googleCalendar.py (queries at :154-160 and :174-181). All values synthetic. Fixture column order keeps every
e-mail column followed by a multi-byte integer so record bytes do not glue it to the next text.
"""

from _common import report, sqlite_fixture, unix_ms

PKG = "com.android.providers.calendar"
DB = "data/data/com.android.providers.calendar/databases/calendar.db"

SCHEMA = """
CREATE TABLE android_metadata (locale TEXT);
CREATE TABLE Calendars (_id INTEGER PRIMARY KEY, account_name TEXT, calendar_access_level INTEGER, account_type TEXT,
  _sync_id TEXT, dirty INTEGER, name TEXT, calendar_displayName TEXT, calendar_color INTEGER, calendar_color_index TEXT,
  visible INTEGER NOT NULL DEFAULT 1, sync_events INTEGER NOT NULL DEFAULT 0,
  calendar_location TEXT, calendar_timezone TEXT, ownerAccount TEXT, maxReminders INTEGER, isPrimary INTEGER, cal_sync8 TEXT);
CREATE TABLE Events (_id INTEGER PRIMARY KEY AUTOINCREMENT, _sync_id TEXT, dirty INTEGER, calendar_id INTEGER NOT NULL,
  title TEXT, eventLocation TEXT, description TEXT, eventStatus INTEGER, organizer TEXT, dtstart INTEGER, dtend INTEGER,
  eventTimezone TEXT, duration TEXT, allDay INTEGER NOT NULL DEFAULT 0, hasAlarm INTEGER NOT NULL DEFAULT 0,
  rrule TEXT, deleted INTEGER NOT NULL DEFAULT 0);
"""


def main() -> None:
    calendars = [
        dict(_id=1, account_name="orin.vasko@example.org", account_type="com.google", name="Personal", calendar_access_level=700, maxReminders=5,
             calendar_displayName="Orin Vasko", calendar_color=-16752540, calendar_color_index="7", visible=1,
             calendar_location=None, calendar_timezone="UTC", ownerAccount="orin.vasko@example.org", isPrimary=1,
             cal_sync8=str(unix_ms(3, 1, 8))),
        dict(_id=2, account_name="Local", account_type="LOCAL", name="Local calendar", calendar_access_level=700, maxReminders=5, calendar_displayName="Local calendar",
             calendar_color=-1, calendar_color_index=None, visible=1, calendar_location=None, calendar_timezone="UTC",
             ownerAccount="Local", isPrimary=0, cal_sync8=None),
    ]
    events = [
        dict(calendar_id=1, _sync_id="evt0001", title="Lantern guild meeting", eventLocation="Hall 3, Testtown",
             description="Bring the quarterly ledger", organizer="orin.vasko@example.org",
             dtstart=unix_ms(3, 10, 9), dtend=unix_ms(3, 10, 10), eventTimezone="UTC", allDay=0, hasAlarm=1),
        dict(calendar_id=1, _sync_id="evt0002", title="Dentist", eventLocation=None, description=None,
             organizer="orin.vasko@example.org", dtstart=unix_ms(3, 12, 14, 30), dtend=unix_ms(3, 12, 15),
             eventTimezone="UTC", allDay=0, hasAlarm=0),
        dict(calendar_id=2, _sync_id=None, title="Harvest festival", eventLocation="Old market", description="all day",
             organizer="Local", dtstart=unix_ms(4, 4, 0), dtend=unix_ms(4, 5, 0), eventTimezone="UTC", allDay=1, hasAlarm=0),
    ]
    report([sqlite_fixture(PKG, DB, SCHEMA, {"Calendars": calendars, "Events": events})])


if __name__ == "__main__":
    main()
