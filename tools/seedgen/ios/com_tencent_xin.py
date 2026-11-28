"""WeChat (iOS) fixture: WCDB_Contact.sqlite (Friend table) as read by iLEAPP scripts/artifacts/weChat.py (MIT).
dbContactRemark is a protobuf blob; field 1 (tag 0x0a, length-delimited) holds the nickname."""

from seedlib import FIRST, UUID1, sqlite_db

PACKAGES = ["com.tencent.xin"]

DDL = """
CREATE TABLE Friend (userName TEXT PRIMARY KEY, type INTEGER DEFAULT 0, certificationFlag INTEGER DEFAULT 0,
  dbContactRemark BLOB, dbContactHeadImage BLOB);
"""


def remark(nick: str) -> bytes:
    raw = nick.encode("utf-8")
    return b"\x0a" + bytes([len(raw)]) + raw


def generate() -> None:
    rows = [
        {"userName": "wxid_0000000000000a01", "type": 3, "dbContactRemark": remark(FIRST[0])},
        {"userName": "wxid_0000000000000a02", "type": 3, "dbContactRemark": remark(FIRST[1])},
        {"userName": "filehelper", "type": 1, "dbContactRemark": remark("File Transfer")},
    ]
    sqlite_db("com.tencent.xin", f"private/var/mobile/Containers/Data/Application/{UUID1}/Documents/0000000000000000000000000000000b/DB/WCDB_Contact.sqlite",
              DDL, {"Friend": rows})
