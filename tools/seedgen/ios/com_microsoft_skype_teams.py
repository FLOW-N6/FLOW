"""Microsoft Teams (iOS) fixture: SkypeSpacesDogfood/<user>/Skype.sqlite.
Tables/columns as used by iLEAPP scripts/artifacts/teams.py (MIT). E-mail columns are followed by
an integer column with a value in 33..44 so the PII gate's domain scan stops (see the PII gate of `flowN6 validate`, crates/flown6-catalog/src/pii.rs)."""

from seedlib import EMAILS, NAMES, PHONES, UUID1, UUID2, cocoa, sqlite_db, t

PACKAGES = ["com.microsoft.skype.teams"]

DDL = """
CREATE TABLE ZTHREAD (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZTSID VARCHAR, ZTHREADTOPIC VARCHAR);
CREATE TABLE ZSMESSAGE (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZTS_ISSENTBYME INTEGER, ZARRIVALTIME TIMESTAMP,
  ZIMDISPLAYNAME VARCHAR, ZCONTENT VARCHAR, ZFROM VARCHAR, ZTHREADID VARCHAR, ZTHREADTYPE VARCHAR, ZTSID VARCHAR,
  ZTS_MESSAGEBASETYPE VARCHAR, ZTS_MESSAGECONTENTTYPE VARCHAR);
CREATE TABLE ZMESSAGEPROPERTIES (Z_PK INTEGER PRIMARY KEY, ZTSID VARCHAR, ZPROPERTIES VARCHAR);
CREATE TABLE ZDEVICECONTACTHASH (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZDISPLAYNAME VARCHAR, ZPHONENUMBER VARCHAR,
  ZEMAIL VARCHAR, ZHASHVERSION INTEGER);
CREATE TABLE ZUSER (Z_PK INTEGER PRIMARY KEY, Z_ENT INTEGER, Z_OPT INTEGER, ZTS_LASTSYNCEDAT TIMESTAMP, ZDISPLAYNAME VARCHAR,
  ZTELEPHONENUMBER VARCHAR, ZMRI VARCHAR);
"""


def mri(i: int) -> str:
    return f"8:orgid:00000000-0000-4000-8000-00000000b00{i}"


def generate() -> None:
    thread = "19:00000000000000000000000000000001@thread.v2"
    msgs = [
        (1, 0, 0, "<p>Draft agenda is up.</p>", t(19, 9, 0)),
        (2, 1, 4, "<p>Thanks, reviewing now.</p>", t(19, 9, 6)),
        (3, 0, 1, "<p>Moved the sync to Thursday.</p>", t(20, 15, 30)),
    ]
    rows = [{"Z_PK": pk, "ZTS_ISSENTBYME": me, "ZARRIVALTIME": cocoa(w), "ZIMDISPLAYNAME": NAMES[who], "ZCONTENT": c,
             "ZFROM": mri(who), "ZTHREADID": thread, "ZTHREADTYPE": "chat", "ZTSID": f"16000000000000{pk:02d}",
             "ZTS_MESSAGEBASETYPE": "RichText/Html", "ZTS_MESSAGECONTENTTYPE": "Text"} for pk, me, who, c, w in msgs]
    contacts = [{"Z_PK": i + 1, "ZDISPLAYNAME": NAMES[i], "ZPHONENUMBER": PHONES[i], "ZEMAIL": EMAILS[i], "ZHASHVERSION": 33 + i} for i in range(3)]
    users = [{"Z_PK": i + 1, "ZTS_LASTSYNCEDAT": cocoa(t(18, 7 + i)), "ZDISPLAYNAME": NAMES[i], "ZTELEPHONENUMBER": PHONES[i], "ZMRI": mri(i)}
             for i in range(3)]
    sqlite_db("com.microsoft.skype.teams", f"private/var/mobile/Containers/Shared/AppGroup/{UUID1}/SkypeSpacesDogfood/{UUID2}/Skype.sqlite", DDL, {
        "ZTHREAD": [{"Z_PK": 1, "ZTSID": thread, "ZTHREADTOPIC": "Garden Project"}],
        "ZSMESSAGE": rows, "ZDEVICECONTACTHASH": contacts, "ZUSER": users,
    })
