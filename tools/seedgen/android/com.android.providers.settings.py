"""Seed fixtures for com.android.providers.settings: settings_secure/global/system.xml (text XML, pre-ABX).

Format: <settings version="N"><setting id name value package defaultValue defaultSysSet/></settings>.
All values synthetic.
"""

from _common import report, text_fixture

PKG = "com.android.providers.settings"
BASE = "data/system/users/0"

SETTINGS = {
    "secure": [
        ("1", "android_id", "0f1e2d3c4b5a6978", "android", None),
        ("2", "bluetooth_name", "Testdevice", "com.android.bluetooth", None),
        ("3", "default_input_method", "com.example.keyboard/.KeyboardService", "android", None),
        ("4", "location_mode", "3", "com.android.settings", "3"),
    ],
    "global": [
        ("10", "device_name", "Testdevice", "com.android.settings", None),
        ("11", "airplane_mode_on", "0", "android", "0"),
        ("12", "adb_enabled", "1", "com.android.settings", "0"),
        ("13", "auto_time_zone", "1", "android", "1"),
    ],
    "system": [
        ("20", "screen_brightness", "102", "android", "102"),
        ("21", "screen_off_timeout", "60000", "com.android.settings", "60000"),
        ("22", "ringtone", "content://media/internal/audio/media/42", "com.android.settings", None),
    ],
}


def xml(rows) -> str:
    out = ["<?xml version='1.0' encoding='utf-8' standalone='yes' ?>", '<settings version="191">']
    for sid, name, value, pkg, default in rows:
        d = f' defaultValue="{default}" defaultSysSet="true"' if default is not None else ""
        out.append(f'  <setting id="{sid}" name="{name}" value="{value}" package="{pkg}"{d} />')
    out.append("</settings>")
    return "\n".join(out) + "\n"


def main() -> None:
    report([text_fixture(PKG, f"{BASE}/settings_{k}.xml", xml(v)) for k, v in SETTINGS.items()])


if __name__ == "__main__":
    main()
