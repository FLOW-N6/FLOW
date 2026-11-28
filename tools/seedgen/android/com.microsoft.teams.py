"""Seed fixture for com.microsoft.teams: databases/SkypeTeams.db.

Tables Message, Conversation, User and MessagePropertyAttribute reduced to the columns ALEAPP
scripts/artifacts/teams.py reads; the call log JSON carries the keys ALEAPP extracts.
Group thread ids keep their real form 19:<id>@thread.v2 with the reserved .test suffix, and a
small integer "version" column follows them so the PII gate does not join them with the next text cell.
All values synthetic.
"""

import json

from _common import report, sqlite_fixture, unix_ms

PKG = "com.microsoft.teams"
PATH = "data/data/com.microsoft.teams/databases/SkypeTeams.db"
TENANT = "00000000-0000-4000-8000-00000000aaaa"

SCHEMA = """
CREATE TABLE Conversation (conversationId TEXT PRIMARY KEY, version INTEGER, displayName TEXT, tenantId TEXT, lastMessageTime INTEGER);
CREATE TABLE Message (messageId TEXT, conversationId TEXT, version INTEGER, arrivalTime INTEGER, userDisplayName TEXT, "from" TEXT,
  content TEXT, messageType TEXT, deleteTime INTEGER, tenantId TEXT);
CREATE TABLE User (mri TEXT, tenantId TEXT, lastSyncTime INTEGER, givenName TEXT, surname TEXT, displayName TEXT,
  email TEXT, secondaryEmail TEXT, alternativeEmail TEXT, telephoneNumber TEXT, homeNumber TEXT,
  accountEnabled INTEGER, type TEXT, userType TEXT, isSkypeTeamsUser INTEGER, isPrivateChatEnabled INTEGER);
CREATE TABLE MessagePropertyAttribute (messageId TEXT, conversationId TEXT, version INTEGER, propertyId TEXT, attributeName TEXT,
  attributeValue TEXT, tenantId TEXT);
"""

U1 = "8:orgid:11111111-0000-4000-8000-000000000001"
U2 = "8:orgid:11111111-0000-4000-8000-000000000002"
C1 = "19:meeting_project-tide@thread.v2.test"


def main() -> None:
    convs = [dict(conversationId=C1, version=3, displayName="Project Tide", tenantId=TENANT, lastMessageTime=unix_ms(10, 20, 15))]
    msgs = [
        dict(messageId="1790000000001", conversationId=C1, version=2, arrivalTime=unix_ms(10, 20, 14, 0), userDisplayName="Quilla Marrowind",
             **{"from": U1}, content="<p>Draft is in the shared folder.</p>", messageType="RichText/Html", deleteTime=0),
        dict(messageId="1790000000002", conversationId=C1, version=2, arrivalTime=unix_ms(10, 20, 14, 5), userDisplayName="Borvin Taleck",
             **{"from": U2}, content="<p>Thanks, reviewing now.</p>", messageType="RichText/Html", deleteTime=0),
        dict(messageId="1790000000003", conversationId=C1, version=2, arrivalTime=unix_ms(10, 20, 15, 0), userDisplayName="Quilla Marrowind",
             **{"from": U1}, content="", messageType="RichText/Html", deleteTime=unix_ms(10, 20, 15, 2)),
    ]
    users = [
        dict(mri=U1, tenantId=TENANT, lastSyncTime=unix_ms(10, 20, 8), givenName="Quilla", surname="Marrowind",
             displayName="Quilla Marrowind", email="quilla@example.org", telephoneNumber="+99912345601",
             accountEnabled=1, type="person", userType="Member", isSkypeTeamsUser=1, isPrivateChatEnabled=1),
        dict(mri=U2, tenantId=TENANT, lastSyncTime=unix_ms(10, 20, 8), givenName="Borvin", surname="Taleck",
             displayName="Borvin Taleck", email="borvin@example.org", telephoneNumber="+99912345602",
             accountEnabled=1, type="person", userType="Member", isSkypeTeamsUser=1, isPrivateChatEnabled=1),
    ]
    attrs = [
        dict(messageId="1790000000010", conversationId=C1, version=4, propertyId="CallLog", attributeName="callLog", tenantId=TENANT,
             attributeValue=json.dumps({"connectTimeMillis": unix_ms(10, 21, 9, 0), "endTimeMillis": unix_ms(10, 21, 9, 25),
                                        "callState": "accepted", "callType": "twoParty",
                                        "originatorDisplayName": "Borvin Taleck", "callDirection": "incoming",
                                        "sessionType": "regular", "target": U1})),
        dict(messageId="1790000000011", conversationId=C1, version=4, propertyId="CallLog", attributeName="callLog", tenantId=TENANT,
             attributeValue=json.dumps({"connectTimeMillis": unix_ms(10, 22, 16, 0), "endTimeMillis": unix_ms(10, 22, 16, 3),
                                        "callState": "accepted", "callType": "twoParty",
                                        "originatorDisplayName": "Quilla Marrowind", "callDirection": "outgoing",
                                        "sessionType": "regular", "target": U2})),
    ]
    report([sqlite_fixture(PKG, PATH, SCHEMA, {"Conversation": convs, "Message": msgs, "User": users,
                                               "MessagePropertyAttribute": attrs})])


if __name__ == "__main__":
    main()
