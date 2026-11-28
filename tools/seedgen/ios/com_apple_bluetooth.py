"""Bluetooth pairing stores. Columns/keys as used by iLEAPP bluetoothPairedLE.py / bluetoothPairedReg.py (MIT)."""

from seedlib import UUID2, cocoa, plist_file, sqlite_db, t, unix

PACKAGES = ["com.apple.bluetooth"]
BASE = f"private/var/containers/Shared/SystemGroup/{UUID2}/Library"


def generate() -> None:
    sqlite_db("com.apple.bluetooth", f"{BASE}/Database/com.apple.MobileBluetooth.ledevices.paired.db", """
CREATE TABLE PairedDevices (Uuid TEXT PRIMARY KEY, Name TEXT, NameOrigin INTEGER, Address TEXT, ResolvedAddress TEXT,
  LastSeenTime REAL, LastConnectionTime REAL);
""", {"PairedDevices": [
        {"Uuid": "00000000-0000-4000-8000-000000000801", "Name": "Brass Buds", "NameOrigin": 1, "Address": "Random 00:00:5E:00:53:21",
         "ResolvedAddress": "Public 00:00:5E:00:53:22", "LastSeenTime": float(unix(t(9, 8, month=5))), "LastConnectionTime": cocoa(t(9, 8, month=5))},
        {"Uuid": "00000000-0000-4000-8000-000000000802", "Name": "Lantern Watch", "NameOrigin": 2, "Address": "Public 00:00:5E:00:53:23",
         "ResolvedAddress": None, "LastSeenTime": float(unix(t(10, 8, month=5))), "LastConnectionTime": None},
    ]})
    plist_file("com.apple.bluetooth", f"{BASE}/Preferences/com.apple.MobileBluetooth.devices.plist", {
        "00:00:5E:00:53:31": {"LastSeenTime": unix(t(11, 17, month=5)), "UserNameKey": "Brass Carriage", "Name": "Carriage Audio",
                              "DeviceIdProduct": 4660, "DefaultName": "CARRIAGE"},
        "00:00:5E:00:53:32": {"LastSeenTime": unix(t(12, 7, month=5)), "Name": "Harbour Speaker", "DefaultName": "HS-1"},
    })
