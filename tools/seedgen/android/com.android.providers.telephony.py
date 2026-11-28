"""Seed fixtures for com.android.providers.telephony: mmssms.db (sms, pdu, part, addr) and telephony.db (siminfo).

Columns: those ALEAPP smsmms.py / siminfo.py read, plus a few realistic AOSP columns. Synthetic values.
"""

from _common import report, sqlite_fixture, unix_ms, unix_s

PKG = "com.android.providers.telephony"
BASE = "data/user_de/0/com.android.providers.telephony/databases"

MMSSMS_SCHEMA = """
CREATE TABLE android_metadata (locale TEXT);
CREATE TABLE threads (_id INTEGER PRIMARY KEY AUTOINCREMENT, date INTEGER DEFAULT 0, message_count INTEGER DEFAULT 0,
  recipient_ids TEXT, snippet TEXT, read INTEGER DEFAULT 1);
CREATE TABLE sms (_id INTEGER PRIMARY KEY, thread_id INTEGER, address TEXT, person INTEGER, date INTEGER,
  date_sent INTEGER DEFAULT 0, protocol INTEGER, read INTEGER DEFAULT 0, status INTEGER DEFAULT -1, type INTEGER,
  reply_path_present INTEGER, subject TEXT, body TEXT, service_center TEXT, locked INTEGER DEFAULT 0,
  sub_id INTEGER DEFAULT -1, error_code INTEGER DEFAULT 0, creator TEXT, seen INTEGER DEFAULT 0);
CREATE TABLE pdu (_id INTEGER PRIMARY KEY AUTOINCREMENT, thread_id INTEGER, date INTEGER, date_sent INTEGER DEFAULT 0,
  msg_box INTEGER, read INTEGER DEFAULT 0, m_id TEXT, sub TEXT, sub_cs INTEGER, ct_t TEXT, m_type INTEGER,
  m_size INTEGER, seen INTEGER DEFAULT 0, sub_id INTEGER DEFAULT -1, creator TEXT);
CREATE TABLE addr (_id INTEGER PRIMARY KEY, msg_id INTEGER, contact_id INTEGER, address TEXT, type INTEGER, charset INTEGER);
CREATE TABLE part (_id INTEGER PRIMARY KEY AUTOINCREMENT, mid INTEGER, seq INTEGER DEFAULT 0, ct TEXT, name TEXT,
  chset INTEGER, cd TEXT, fn TEXT, cid TEXT, cl TEXT, ctt_s INTEGER, ctt_t TEXT, _data TEXT, text TEXT);
"""

TELEPHONY_SCHEMA = """
CREATE TABLE android_metadata (locale TEXT);
CREATE TABLE siminfo (_id INTEGER PRIMARY KEY AUTOINCREMENT, icc_id TEXT NOT NULL, sim_id INTEGER DEFAULT -1,
  display_name TEXT, carrier_name TEXT, name_source INTEGER DEFAULT 0, color INTEGER DEFAULT 0, number TEXT,
  display_number_format INTEGER NOT NULL DEFAULT 1, mcc_string TEXT, mnc_string TEXT, iso_country_code TEXT,
  carrier_id INTEGER DEFAULT -1, card_id TEXT NOT NULL, imsi TEXT, is_embedded INTEGER DEFAULT 0);
"""


def main() -> None:
    sms = [
        dict(_id=1, thread_id=1, address="+99955501001", person=1, date=unix_ms(4, 10, 8, 30, 5), date_sent=unix_ms(4, 10, 8, 30, 1),
             read=1, type=1, body="Morning! Is the ferry still at nine?", service_center="+99955500000", error_code=0, seen=1),
        dict(_id=2, thread_id=1, address="+99955501001", person=1, date=unix_ms(4, 10, 8, 32, 40), date_sent=0,
             read=1, type=2, body="Yes, nine sharp at pier four.", service_center=None, error_code=0, seen=1),
        dict(_id=3, thread_id=2, address="+99955501002", person=None, date=unix_ms(4, 11, 19, 2, 0), date_sent=unix_ms(4, 11, 19, 1, 58),
             read=0, type=1, body="Your parcel code is 4417.", service_center="+99955500000", error_code=0, seen=0),
        dict(_id=4, thread_id=2, address="+99955501002", person=None, date=unix_ms(4, 11, 19, 5, 0), date_sent=0,
             read=1, type=3, body="thanks, will pick it", service_center=None, error_code=0, seen=1),
    ]
    threads = [dict(_id=1, date=unix_ms(4, 10, 8, 32, 40), message_count=2, recipient_ids="1", snippet="Yes, nine sharp at pier four."),
               dict(_id=2, date=unix_ms(4, 11, 19, 5, 0), message_count=2, recipient_ids="2", snippet="thanks, will pick it"),
               dict(_id=3, date=unix_ms(4, 12, 14, 0, 0), message_count=2, recipient_ids="1", snippet="")]
    pdu = [
        dict(_id=1, thread_id=3, date=unix_s(4, 12, 14, 0, 0), date_sent=unix_s(4, 12, 13, 59, 55), msg_box=1, read=1,
             m_id="mid-0001", ct_t="application/vnd.wap.multipart.related", m_type=132, m_size=20480),
        dict(_id=2, thread_id=3, date=unix_s(4, 12, 14, 3, 0), date_sent=0, msg_box=2, read=1,
             m_id="mid-0002", ct_t="application/vnd.wap.multipart.related", m_type=128, m_size=512),
    ]
    addr = [
        dict(_id=1, msg_id=1, address="+99955501001", type=0x89, charset=106),
        dict(_id=2, msg_id=1, address="+99955509999", type=0x97, charset=106),
        dict(_id=3, msg_id=2, address="insert-address-token", type=0x89, charset=106),
        dict(_id=4, msg_id=2, address="+99955501001", type=0x97, charset=106),
        dict(_id=5, msg_id=2, address="+99955501003", type=0x82, charset=106),
    ]
    part = [
        dict(_id=1, mid=1, seq=-1, ct="application/smil", cl="smil.xml", text="<smil><body/></smil>"),
        dict(_id=2, mid=1, seq=0, ct="image/jpeg", cl="IMG_0001.jpg", name="IMG_0001.jpg",
             _data="/data/user_de/0/com.android.providers.telephony/app_parts/PART_1775995200000_IMG_0001.jpg"),
        dict(_id=3, mid=1, seq=1, ct="text/plain", cl="text_0.txt", chset=106, text="View from the lighthouse"),
        dict(_id=4, mid=2, seq=0, ct="text/plain", cl="text_0.txt", chset=106, text="Lovely, see you Sunday"),
    ]
    siminfo = [
        dict(_id=1, icc_id="8999001000000000017", sim_id=0, display_name="Testnet 1", carrier_name="Testnet Mobile",
             number="+99955509999", mcc_string="001", mnc_string="01", iso_country_code="zz", carrier_id=1,
             card_id="8999001000000000017", imsi="001010000000017"),
        dict(_id=2, icc_id="8999001000000000025", sim_id=-1, display_name="Travel eSIM", carrier_name="Roamwell",
             number="+99955508888", mcc_string="001", mnc_string="02", iso_country_code="zz", carrier_id=2,
             card_id="eid-0001", imsi="001020000000025", is_embedded=1),
    ]
    report([
        sqlite_fixture(PKG, f"{BASE}/mmssms.db", MMSSMS_SCHEMA,
                       {"threads": threads, "sms": sms, "pdu": pdu, "addr": addr, "part": part}),
        sqlite_fixture(PKG, f"{BASE}/telephony.db", TELEPHONY_SCHEMA, {"siminfo": siminfo}),
    ])


if __name__ == "__main__":
    main()
