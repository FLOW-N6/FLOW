#!/usr/bin/env python3
"""Generates telephony.db in the Android 7 schema (siminfo without imsi, iso_country_code, carrier_id) for
the variant `android7` of android/com.android.providers.telephony/sim_info.
Usage: make_telephony_android7_fixture.py <catalog-dir>. Values made up (test prefix +999).
"""
import sqlite3, sys
from pathlib import Path

SCHEMA = """CREATE TABLE siminfo(_id INTEGER PRIMARY KEY AUTOINCREMENT,icc_id TEXT NOT NULL,sim_id INTEGER DEFAULT -1,
display_name TEXT,carrier_name TEXT,name_source INTEGER DEFAULT 0,color INTEGER DEFAULT 0,number TEXT,
display_number_format INTEGER NOT NULL DEFAULT 1,data_roaming INTEGER DEFAULT 0,mcc INTEGER DEFAULT 0,mnc INTEGER DEFAULT 0);"""


def main():
    p = Path(sys.argv[1]) / "fixtures/com.android.providers.telephony/android7/data/user_de/0/com.android.providers.telephony/databases/telephony.db"
    p.parent.mkdir(parents=True, exist_ok=True)
    if p.exists():
        p.unlink()
    db = sqlite3.connect(p)
    db.executescript(SCHEMA)
    db.execute("INSERT INTO siminfo (icc_id, sim_id, display_name, carrier_name, number, mcc, mnc)"
               " VALUES ('8999000000000000017', 0, 'Kite SIM', 'Lantern Mobile', '+99955550117', 999, 1)")
    db.commit(); db.close()
    print("wrote", p)


if __name__ == "__main__":
    main()
