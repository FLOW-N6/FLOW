"""macOS /Library/Receipts/InstallHistory.plist seed fixture (keys: Plaso plist_plugins/install_history.py lines 39-41)."""

from seedlib import plist_file, t

PACKAGES = ["com.apple.installer"]


def generate() -> None:
    entries = [
        {"date": t(1, 7, 0), "displayName": "macOS 26.1", "displayVersion": "26.1", "processName": "softwareupdated", "packageIdentifiers": []},
        {"date": t(15, 11, 20), "displayName": "Lantern Toolkit", "displayVersion": "2.4.0", "processName": "Installer",
         "packageIdentifiers": ["org.example.lanterntoolkit.pkg"]},
        {"date": t(16, 12, 5), "displayName": "XProtectPlistConfigData", "displayVersion": "5300", "processName": "softwareupdated",
         "packageIdentifiers": ["com.apple.pkg.XProtectPlistConfigData_10_15.16U4000"]},
    ]
    for e in entries:
        e["date"] = e["date"].replace(tzinfo=None)
    plist_file("com.apple.installer", "Library/Receipts/InstallHistory.plist", entries, binary=False)
