"""com.microsoft.edge seed fixtures (Windows, macOS, Linux profiles). Schemas: see chromium_common.py."""

from chromium_common import build

PACKAGES = ["com.microsoft.edge"]


def generate() -> None:
    build("com.microsoft.edge", "Users/quorvin/AppData/Local/Microsoft/Edge/User Data", windows=True)
    build("com.microsoft.edge", "Users/quorvin/Library/Application Support/Microsoft Edge", windows=False)
    build("com.microsoft.edge", "home/quorvin/.config/microsoft-edge", windows=False)
