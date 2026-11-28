"""Wi-Fi known-network plists (iOS 14+ and legacy). Keys as used by iLEAPP appleWifiPlist.py (MIT)."""

from seedlib import plist_file, t

PACKAGES = ["com.apple.wifi"]
DIR = "private/var/preferences/SystemConfiguration"


def _n(d):
    return d.replace(tzinfo=None)


def generate() -> None:
    nets = {}
    for i, (ssid, bssid, reason) in enumerate((("LanternNet", "00:00:5e:00:53:10", "UserJoin"),
                                               ("Boathouse-Guest", "00:00:5e:00:53:11", "Captive"),
                                               ("Workshop5G", "00:00:5e:00:53:12", "Shared"))):
        nets[f"wifi.network.ssid.{ssid}"] = {
            "SSID": ssid.encode(), "AddReason": reason, "BundleID": "com.apple.Preferences", "Hidden": i == 2,
            "AddedAt": _n(t(1 + i, 9, month=5)), "UpdatedAt": _n(t(5 + i, 9, month=5)), "JoinedByUserAt": _n(t(1 + i, 9, 1, month=5)),
            "JoinedBySystemAt": _n(t(6 + i, 8, month=5)), "LastDiscoveredAt": _n(t(7 + i, 8, month=5)),
            "CaptiveProfile": {"CaptiveNetwork": i == 1},
            "__OSSpecific__": {"BSSID": bssid, "networkUsage": 12.5 * (i + 1), "prevJoined": _n(t(4 + i, 18, month=5)),
                               "WiFiNetworkPasswordModificationDate": _n(t(1 + i, 9, month=5))},
        }
    plist_file("com.apple.wifi", f"{DIR}/com.apple.wifi.known-networks.plist", nets)
    plist_file("com.apple.wifi", f"{DIR}/com.apple.wifi.plist", {
        "KeepWiFiPoweredAirplaneMode": False,
        "List of known networks": [
            {"SSID_STR": "LanternNet", "BSSID": "0:0:5e:0:53:10", "networkUsage": 30.0, "enabled": True, "Hidden": False,
             "80211D_IE": {"IE_KEY_80211D_COUNTRY_CODE": "ZZ"},
             "WPS_PROB_RESP_IE": {"IE_KEY_WPS_DEV_NAME": "Lantern Router", "IE_KEY_WPS_MANUFACTURER": "Brassworks"},
             "lastUpdated": _n(t(2, 10, month=5)), "lastAutoJoined": _n(t(3, 7, month=5)), "lastJoined": _n(t(1, 9, month=5))},
            {"SSID_STR": "Harbour-Free", "BSSID": "0:0:5e:0:53:13", "networkUsage": 2.0, "enabled": True, "Hidden": False,
             "lastUpdated": _n(t(4, 10, month=5)), "lastJoined": _n(t(4, 9, month=5))},
        ],
    })
