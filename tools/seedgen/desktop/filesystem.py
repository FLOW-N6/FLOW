"""Small synthetic files for the per-platform filesystem/timestamps descriptions (content only; the
timestamps come from the image's file system, so a directory fixture carries the checkout's times)."""

from seedlib import bytes_file

PACKAGES = ["filesystem"]

FILES = {
    "Users/quorvin/Documents/lanterns.txt": b"Lantern inventory: 3 brass, 2 tin.\r\n",
    "Users/quorvin/Desktop/tides.txt": b"High tide 06:12, low tide 12:30.\n",
    "home/quorvin/notes/harbor.txt": b"Harbor gate opens at dawn.\n",
    "private/var/mobile/Documents/memo.txt": b"Buy lamp oil.\n",
}


def generate() -> None:
    for path, data in FILES.items():
        bytes_file("filesystem", path, data)
