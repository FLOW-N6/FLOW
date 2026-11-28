"""com.brave.Browser seed fixtures (Windows, macOS, Linux profiles). Schemas: see chromium_common.py."""

from chromium_common import build

PACKAGES = ["com.brave.Browser"]


def generate() -> None:
    build("com.brave.Browser", "Users/quorvin/AppData/Local/BraveSoftware/Brave-Browser/User Data", windows=True)
    build("com.brave.Browser", "Users/quorvin/Library/Application Support/BraveSoftware/Brave-Browser", windows=False)
    build("com.brave.Browser", "home/quorvin/.config/BraveSoftware/Brave-Browser", windows=False)
