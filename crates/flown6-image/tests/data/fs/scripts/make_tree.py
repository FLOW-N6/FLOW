#!/usr/bin/env python3
"""Builds the deterministic source tree that is copied into every test file system image.

Usage: make_tree.py <dst> [--no-symlink] [--no-sparse]
"""
import os
import sys

T_HELLO = 1614834366  # 2021-03-04T05:06:06Z (even, FAT has 2 s resolution)
T_OTHER = 1600000000  # 2020-09-13T12:26:40Z


def write(path, data, t=T_OTHER):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as f:
        f.write(data)
    os.utime(path, (t, t))


def main():
    dst = sys.argv[1]
    no_symlink = "--no-symlink" in sys.argv
    os.makedirs(dst, exist_ok=True)
    write(f"{dst}/hello.txt", b"Hello, Wombyte!\n", T_HELLO)
    write(f"{dst}/empty.txt", b"")
    write(f"{dst}/dir1/dir2/nested.txt", b"nested file\n")
    write(f"{dst}/big.bin", bytes(((i * 31) + (i >> 8)) & 0xFF for i in range(300000)))
    write(f"{dst}/ünïcödé-文件.txt", "unicode ✓\n".encode())
    # sparse: 8 data runs of 4096 bytes every 128 KiB, total size not block-aligned
    with open(f"{dst}/sparse.bin", "wb") as f:
        for k in range(8):
            f.seek(k * 131072)
            f.write(bytes([k + 1]) * 4096)
        f.truncate(1050000)
    os.utime(f"{dst}/sparse.bin", (T_OTHER, T_OTHER))
    for i in range(150):
        write(f"{dst}/many/entry_with_a_fairly_long_name_{i:04}.txt", f"file {i}\n".encode())
    if not no_symlink:
        os.symlink("hello.txt", f"{dst}/link")
    for root, dirs, _ in os.walk(dst, topdown=False):
        for d in dirs:
            os.utime(os.path.join(root, d), (T_OTHER, T_OTHER))


if __name__ == "__main__":
    main()
