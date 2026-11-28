"""com.google.Chrome seed fixtures (Windows, macOS, Linux profiles). Schemas: see chromium_common.py."""

from chromium_common import build

PACKAGES = ["com.google.Chrome"]


def generate() -> None:
    build("com.google.Chrome", "Users/quorvin/AppData/Local/Google/Chrome/User Data", windows=True)
    build("com.google.Chrome", "Users/quorvin/Library/Application Support/Google/Chrome", windows=False)
    build("com.google.Chrome", "home/quorvin/.config/google-chrome", windows=False)
