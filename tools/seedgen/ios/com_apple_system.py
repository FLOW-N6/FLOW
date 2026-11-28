"""SystemVersion.plist fixture. Keys as used by iLEAPP systemVersionPlist.py (MIT)."""

from seedlib import plist_file

PACKAGES = ["com.apple.system"]


def generate() -> None:
    plist_file("com.apple.system", "System/Library/CoreServices/SystemVersion.plist", {
        "BuildID": "00000000-0000-4000-8000-000000000b01", "ProductBuildVersion": "23E100", "ProductCopyright": "1983-2026 Apple Inc.",
        "ProductName": "iPhone OS", "ProductVersion": "26.4", "SystemImageID": "00000000-0000-4000-8000-000000000b02",
    }, binary=False)
