"""Seed fixtures for com.sec.android.app.sbrowser (Samsung Internet), profile app_sbrowser/Default.

Samsung Internet is Chromium-based; ALEAPP reads its History, Cookies and Bookmarks with the same
code as Chrome (chrome.py:12, chromeCookies.py:11, chromeBookmarks.py:18 list */app_sbrowser/Default/...).
Fixtures reuse the synthetic Chromium profile from _chromium.py.
"""

import _chromium
from _common import report

PKG = "com.sec.android.app.sbrowser"
BASE = "data/data/com.sec.android.app.sbrowser/app_sbrowser/Default"


def main() -> None:
    report([
        _chromium.history(PKG, f"{BASE}/History"),
        _chromium.cookies(PKG, f"{BASE}/Cookies"),
        _chromium.bookmarks(PKG, f"{BASE}/Bookmarks"),
    ])


if __name__ == "__main__":
    main()
