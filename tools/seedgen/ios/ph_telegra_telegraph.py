"""Telegram (iOS) fixture: telegram-data/accounts-metadata/atomic-state, the JSON account roster
read by iLEAPP scripts/artifacts/telegramAccounts.py (MIT)."""

from seedlib import UUID1, json_file

PACKAGES = ["ph.telegra.Telegraph"]


def generate() -> None:
    state = {
        "currentRecordId": "-1000000000000000001",
        "accessChallengeData": {},
        "records": [
            {"id": "-1000000000000000001", "attributes": [{"sortOrder": {"order": 0}}, {"environment": {"environment": 0}}]},
            {"id": "-1000000000000000002", "attributes": [{"environment": {"environment": 1}}, {"sortOrder": {"order": 1}}]},
        ],
    }
    json_file("ph.telegra.Telegraph", f"private/var/mobile/Containers/Shared/AppGroup/{UUID1}/telegram-data/accounts-metadata/atomic-state", state)
