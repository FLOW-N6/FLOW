#!/usr/bin/env python3
"""Generates synthetic cryptographic artifacts for the source kind `crypto` (ADR 0040) and the
matching ground truth. Usage: make_crypto_fixtures.py <catalog-dir>

Covered: AESCrypt file, OpenPGP public key (ASCII armor) with expiry date, OpenPGP
message (PKESK), GnuPG keybox (pubring.kbx), GnuPG private key (S-expression) and a
BitLocker recovery key (UTF-16). All values are made up (user quorvin,
example domains/documentation addresses). The OpenPGP fingerprints are computed here and go into
the ground truth, so the reader must reproduce them.
"""
import base64
import hashlib
import json
import struct
import sys
from datetime import datetime, timezone
from pathlib import Path

USER = "quorvin"
CREATED = int(datetime(2026, 10, 1, 9, 0, 0, tzinfo=timezone.utc).timestamp())
EXPIRES_REL = 2 * 365 * 24 * 3600  # two years.
OID_ED25519 = bytes([0x2B, 0x06, 0x01, 0x04, 0x01, 0xDA, 0x47, 0x0F, 0x01])
UID = f"{USER} <{USER}@example.invalid>"


def pubkey_body(point32: bytes) -> bytes:
    """v4 EdDSA public key packet body."""
    mpi_point = b"\x40" + point32            # 0x40 prefix for native EC points.
    bits = (len(mpi_point) * 8) - 0           # a rough bit length is enough for the reader.
    # exact bit length of the leading bytes:
    bl = len(mpi_point) * 8
    v = int.from_bytes(mpi_point, "big")
    bl = v.bit_length()
    mpi = struct.pack(">H", bl) + mpi_point
    return bytes([4]) + struct.pack(">I", CREATED) + bytes([22]) + bytes([len(OID_ED25519)]) + OID_ED25519 + mpi


def fingerprint(body: bytes) -> str:
    h = hashlib.sha1(b"\x99" + struct.pack(">H", len(body)) + body).hexdigest().upper()
    return h


def old_packet(tag: int, body: bytes) -> bytes:
    if len(body) < 256:
        return bytes([0x80 | (tag << 2)]) + bytes([len(body)]) + body
    return bytes([0x80 | (tag << 2) | 1]) + struct.pack(">H", len(body)) + body


def signature_with_expiry() -> bytes:
    # v4 signature type 0x13; the reader only reads the hashed subpackets (type 9 = expiry).
    sub = bytes([5, 9]) + struct.pack(">I", EXPIRES_REL)          # len=5, type 9, 4 bytes.
    sub += bytes([5, 2]) + struct.pack(">I", CREATED)            # signature time (type 2).
    body = bytes([4, 0x13, 22, 8]) + struct.pack(">H", len(sub)) + sub
    body += struct.pack(">H", 0)                                  # no unhashed subpackets.
    body += b"\x12\x34"                                           # left16.
    body += struct.pack(">H", 256) + b"\x00" * 32                # dummy MPI.
    return old_packet(2, body)


def armor(kind: str, data: bytes) -> bytes:
    b64 = base64.b64encode(data).decode()
    lines = [b64[i:i + 64] for i in range(0, len(b64), 64)]
    out = f"-----BEGIN PGP {kind}-----\n\n" + "\n".join(lines) + f"\n-----END PGP {kind}-----\n"
    return out.encode()


def keybox(keyblock: bytes) -> bytes:
    # First blob: magic "KBXf" at offset 8.
    first = bytearray(32)
    struct.pack_into(">I", first, 0, 32)
    first[4] = 1
    first[5] = 1
    first[8:12] = b"KBXf"
    # Second blob: len(4) | type(1)=2 | three bytes rest of header | keyblock from offset 8.
    blob = bytearray(8)
    blob[4] = 2
    blob += keyblock
    struct.pack_into(">I", blob, 0, len(blob))
    return bytes(first) + bytes(blob)


def main():
    cat = Path(sys.argv[1])
    seed = cat / "fixtures/Crypto/seed"
    docs = seed / f"Users/{USER}/Documents"
    dls = seed / f"Users/{USER}/Downloads"
    gnupg = seed / f"Users/{USER}/AppData/Roaming/gnupg"
    pkd = gnupg / "private-keys-v1.d"
    for d in (docs, dls, pkd):
        d.mkdir(parents=True, exist_ok=True)

    truth = []

    # --- AESCrypt ---
    tool = "aescrypt (Windows GUI) 3.10"
    ext = b"CREATED_BY\x00" + tool.encode()
    aes = b"AES" + bytes([2, 0]) + struct.pack(">H", len(ext)) + ext + b"\x00\x00" + b"\x00" * 48
    (docs / "notes.txt.aes").write_bytes(aes)
    truth.append({
        "artifact": "windows/Crypto/aescrypt_files",
        "match": {"id": "notes.txt.aes:0"},
        "expect": {"version": 2, "tool": tool},
        "origin": "synthesized",
    })

    # --- OpenPGP public key + message ---
    point = bytes(range(32))
    body = pubkey_body(point)
    fp = fingerprint(body)
    key_id = fp[-16:]
    keyblock = old_packet(6, body) + old_packet(13, UID.encode()) + signature_with_expiry()
    asc = armor("PUBLIC KEY BLOCK", keyblock)
    (dls / f"{USER}_0x{key_id[-8:]}_public.asc").write_bytes(asc)
    created_iso = datetime.fromtimestamp(CREATED, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    expires_iso = datetime.fromtimestamp(CREATED + EXPIRES_REL, timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    truth.append({
        "artifact": "windows/Crypto/openpgp_keys",
        "match": {"id": f"{USER}_0x{key_id[-8:]}_public.asc:0"},
        "expect": {
            "key_id": key_id, "fingerprint": fp,
            "algorithm": "EdDSA (Ed25519)", "user_id": UID, "email": f"{USER}@example.invalid",
            "timestamp": created_iso, "expires": expires_iso, "is_secret": False,
        },
        "origin": "synthesized",
    })

    # Message to the same key (PKESK, ECDH).
    pkesk = bytes([3]) + bytes.fromhex(key_id) + bytes([18]) + struct.pack(">H", 263) + b"\x40" + b"\x11" * 32
    msg = armor("MESSAGE", old_packet(1, pkesk))
    (dls / "secret_message.asc").write_bytes(msg)
    truth.append({
        "artifact": "windows/Crypto/openpgp_messages",
        "match": {"id": "secret_message.asc:0"},
        "expect": {"recipient": key_id, "encryption": "public-key"},
        "origin": "synthesized",
    })

    # --- GnuPG keybox ---
    (gnupg / "pubring.kbx").write_bytes(keybox(old_packet(6, body) + old_packet(13, UID.encode())))
    truth.append({
        "artifact": "windows/Crypto/openpgp_keys",
        "match": {"id": "pubring.kbx:0"},
        "expect": {"fingerprint": fp, "user_id": UID},
        "origin": "synthesized",
    })

    # --- GnuPG private key (S-expression) ---
    keygrip = "AB12CD34EF5607890123456789ABCDEF01234567"
    sexp = (
        "Created: 20261001T090000\n"
        "Key: (protected-private-key (ecc (curve Ed25519)(flags eddsa)(q\n"
        "  #40000102030405060708#)\n"
        " (protected openpgp-s2k3-ocb-aes ((sha1 #0011223344556677#\n"
        '  "10754048")#8899AABBCCDDEEFF#)#DEADBEEF#)(protected-at "20261001T090030")))\n'
    )
    (pkd / f"{keygrip}.key").write_bytes(sexp.encode())
    truth.append({
        "artifact": "windows/Crypto/gnupg_private_keys",
        "match": {"id": f"{keygrip}.key:0"},
        "expect": {
            "keygrip": keygrip, "protected": True,
            "algorithm": "EdDSA (Ed25519)", "scheme": "openpgp-s2k3-ocb-aes",
        },
        "origin": "synthesized",
    })

    # --- BitLocker recovery key (UTF-16LE) ---
    guid = "A1B2C3D4-E5F6-4789-8A0B-1C2D3E4F5061"
    rkey = "123456-234567-345678-456789-567890-678901-789012-890123"
    txt = (
        "BitLocker Drive Encryption recovery key\n\n"
        "Identifier:\n\n\t" + guid + "\n\n"
        "Recovery Key:\n\n\t" + rkey + "\n"
    )
    (docs / f"BitLocker Recovery Key {guid}.TXT").write_bytes(txt.encode("utf-16-le"))
    truth.append({
        "artifact": "windows/Crypto/bitlocker_recovery_keys",
        "match": {"id": f"BitLocker Recovery Key {guid}.TXT:0"},
        "expect": {"identifier": guid, "recovery_key": rkey},
        "origin": "synthesized",
    })

    tdir = cat / "truth/Crypto/seed"
    tdir.mkdir(parents=True, exist_ok=True)
    with (tdir / "truth.jsonl").open("w") as f:
        for t in truth:
            f.write(json.dumps(t, ensure_ascii=False) + "\n")
    print(f"Fixtures under {seed}, truth under {tdir}")


if __name__ == "__main__":
    main()
