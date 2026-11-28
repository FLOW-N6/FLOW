"""Seed fixture for ch.threema.app: shared_prefs/ch.threema.app_preferences.xml.

An Android shared_prefs map with the account keys ALEAPP scripts/artifacts/Threema.py reads
(identity, nickname, linked_mobile) and a few other entries. All values synthetic.
"""

from _common import report, text_fixture

PKG = "ch.threema.app"
PATH = "data/data/ch.threema.app/shared_prefs/ch.threema.app_preferences.xml"

XML = """<?xml version='1.0' encoding='utf-8' standalone='yes' ?>
<map>
    <string name="identity">ZXQ7TEST</string>
    <string name="nickname">Orrin V</string>
    <string name="linked_mobile">+99912340000</string>
    <boolean name="pref_sync_contacts" value="false" />
    <string name="pref_theme">1</string>
    <long name="pref_last_backup" value="1790000000000" />
</map>
"""


def main() -> None:
    report([text_fixture(PKG, PATH, XML)])


if __name__ == "__main__":
    main()
