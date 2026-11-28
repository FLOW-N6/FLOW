"""Minimal protobuf wire-format writer for the Android seed-fixture generators (stdlib only).

Builds messages from (field number, value) pairs so fixtures can hold protobuf blobs:
int/bool -> varint, float -> 64-bit double, str/bytes -> length-delimited, list -> nested message.
Negative ints are written as 64-bit two's complement varints (proto int32/int64 semantics).
"""

from __future__ import annotations

import struct


def _varint(n: int) -> bytes:
    if n < 0:
        n += 1 << 64
    out = bytearray()
    while True:
        b = n & 0x7F
        n >>= 7
        if n:
            out.append(b | 0x80)
        else:
            out.append(b)
            return bytes(out)


def message(*fields: tuple[int, object]) -> bytes:
    """message((1, 92), (4, "Etc/UTC"), (1, [(1, 3)])) – a list value is a nested message."""
    out = bytearray()
    for num, value in fields:
        if value is None:
            continue
        if isinstance(value, bool):
            out += _varint(num << 3) + _varint(int(value))
        elif isinstance(value, int):
            out += _varint(num << 3) + _varint(value)
        elif isinstance(value, float):
            out += _varint(num << 3 | 1) + struct.pack("<d", value)
        elif isinstance(value, (str, bytes, list)):
            if isinstance(value, str):
                payload = value.encode("utf-8")
            elif isinstance(value, list):
                payload = message(*value)
            else:
                payload = value
            out += _varint(num << 3 | 2) + _varint(len(payload)) + payload
        else:
            raise TypeError(type(value))
    return bytes(out)
