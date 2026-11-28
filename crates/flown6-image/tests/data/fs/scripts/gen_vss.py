#!/usr/bin/env python3
"""Builds a volume with shadow copies (VSS) from several states of the same NTFS image.

Usage:
  gen_vss.py --out OUT.img --snapshot S1.img S1.bitmap [--snapshot S2.img S2.bitmap ...]
             --current CUR.img [--overlay] [--list-entries N]

The states are equally sized dumps of the same device at different times (oldest
shadow copy first); the NTFS occupies only the front part of the device (mkntfs with
sector count), the rest is reserved for catalog and stores. `*.bitmap` is the
cluster bitmap of the respective state (`ntfscat IMG '$Bitmap'`).

Written strictly according to the public format description "Volume Shadow Snapshot
(VSS) format" (libyal, libvshadow documentation):

- Volume header at 0x1E00 (record type 1) with the catalog offset.
- Catalog block (record type 2) with, per shadow copy, one type 2 entry (volume size,
  store GUID, creation time) and one type 3 entry (store offsets); newest first, with
  an unused entry (type 1) in between, because per the description the order does not follow age.
- Per store, contiguous in the reserved area: store header (record type 4) with
  store information, block range list (5), bitmap (6), for newer stores the previous
  bitmap (6), block list (3, chained) and the saved 16-KiB blocks.

Copy-on-write is emulated: store i receives every block that changed between state i and
state i+1 and was in use at time i or in an older shadow copy.
Blocks that were unused at the time are not saved and are marked in the bitmap
(set bit = unused).

With --overlay, blocks of the first store in which only some 512-byte parts changed get
an overlay entry (flag 0x02, bitmap of the changed parts); the remaining
parts of the saved block are then filled with 0xEE and must come from the volume.
--list-entries limits the entries per block list block (default 508 = full) so that
chaining occurs.

Not emulated: forwarders, stores as NTFS files under `System Volume Information`,
everything the description lists as unknown (those fields are 0). The result is
a simulation, not a volume written by Windows.

At the end the script reads back every shadow copy with its own simple resolver
and compares all blocks in use at the time with the state.
"""
import argparse
import struct
import sys
import uuid

BLOCK = 16384
HDR = 128
VSS_ID = uuid.UUID('3808876b-c176-4e48-b7ae-04046e6cc752').bytes_le
FILETIME_BASE = (1600000000 + 11644473600) * 10_000_000   # 2020-09-13 12:26:40 UTC
DAY = 86400 * 10_000_000


def block_header(rec, rel, cur, nxt, info_size=0):
    h = VSS_ID + struct.pack('<IIQQQQ', 1, rec, rel, cur, nxt, info_size)
    return h.ljust(HDR, b'\0')


def used_blocks(bitmap, cluster, ntfs_blocks, total_blocks):
    """Used 16-KiB blocks according to the NTFS cluster bitmap; everything past the NTFS counts as used."""
    used = set(range(ntfs_blocks, total_blocks))
    per = BLOCK // cluster
    for b in range(ntfs_blocks):
        for c in range(b * per, (b + 1) * per):
            if c // 8 < len(bitmap) and bitmap[c // 8] >> (c % 8) & 1:
                used.add(b)
                break
    return used


def bitmap_bytes(unused, total_blocks):
    out = bytearray((total_blocks + 7) // 8)
    for b in unused:
        out[b // 8] |= 1 << (b % 8)
    # pad to 32-bit values
    return bytes(out).ljust((len(out) + 3) // 4 * 4, b'\0')


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument('--out', required=True)
    ap.add_argument('--snapshot', nargs=2, action='append', required=True, metavar=('IMG', 'BITMAP'))
    ap.add_argument('--current', required=True)
    ap.add_argument('--overlay', action='store_true')
    ap.add_argument('--list-entries', type=int, default=(BLOCK - HDR) // 32)
    a = ap.parse_args()

    states = [open(p, 'rb').read() for p, _ in a.snapshot] + [open(a.current, 'rb').read()]
    size = len(states[-1])
    assert all(len(s) == size for s in states) and size % BLOCK == 0
    boot = states[-1]
    assert boot[3:11] == b'NTFS    '
    bps, spc = struct.unpack_from('<HB', boot, 0x0B)
    cluster = bps * spc
    assert BLOCK % cluster == 0
    ntfs_size = (struct.unpack_from('<Q', boot, 0x28)[0] + 1) * bps
    ntfs_blocks = -(-ntfs_size // BLOCK)
    total = size // BLOCK
    for s in states:
        assert not any(s[ntfs_blocks * BLOCK:]), 'reserved area not empty'
    used = [used_blocks(open(p, 'rb').read(), cluster, ntfs_blocks, total) for _, p in a.snapshot]
    n = len(used)

    out = bytearray(states[-1])
    pos = ntfs_blocks * BLOCK          # next free block in the reserved area

    def alloc(count=1):
        nonlocal pos
        off = pos
        pos += count * BLOCK
        if pos > size:
            sys.exit('reserved area too small')
        return off

    def put(off, data):
        assert len(data) <= BLOCK
        out[off:off + len(data)] = data

    catalog = alloc()
    entries = []                       # catalog entries per shadow copy
    protected = set()
    for i in range(n):
        old, new = states[i], states[i + 1]
        protected |= used[i]
        changed = [b for b in range(ntfs_blocks)
                   if b in protected and old[b * BLOCK:(b + 1) * BLOCK] != new[b * BLOCK:(b + 1) * BLOCK]]
        guid = uuid.UUID(int=0x5eed0000_0000_4000_8000_000000000000 + i + 1).bytes_le
        base = alloc(0)
        rel = lambda off: off - base

        header = alloc()
        ranges = alloc()
        bitmap = alloc()
        prev = alloc() if i > 0 else 0
        # store header with store information
        machine = 'FLOWTEST'.encode('utf-16-le')
        info = (uuid.UUID(int=0x1f0).bytes_le + uuid.UUID(int=0x2f0 + i).bytes_le
                + uuid.UUID(int=0x3f0 + i).bytes_le + struct.pack('<IIII', 0x0D, 0, 0x0042000D, 0)
                + struct.pack('<H', len(machine)) + machine + struct.pack('<H', len(machine)) + machine)
        put(header, block_header(4, rel(header), header, 0, len(info)) + info)
        put(bitmap, block_header(6, rel(bitmap), bitmap, 0)
            + bitmap_bytes(set(range(total)) - used[i], total))
        if prev:
            put(prev, block_header(6, rel(prev), prev, 0)
                + bitmap_bytes(set(range(total)) - used[i - 1], total))

        # block list and data
        nlists = max(1, -(-len(changed) // a.list_entries))
        lists = [alloc() for _ in range(nlists)]
        descs = []
        stats = {'regular': 0, 'overlay': 0}
        for b in changed:
            data = alloc()
            o, nw = old[b * BLOCK:(b + 1) * BLOCK], new[b * BLOCK:(b + 1) * BLOCK]
            mask = sum(1 << k for k in range(32) if o[k * 512:(k + 1) * 512] != nw[k * 512:(k + 1) * 512])
            if a.overlay and i == 0 and mask != 0xFFFFFFFF:
                blk = b''.join(o[k * 512:(k + 1) * 512] if mask >> k & 1 else b'\xEE' * 512
                               for k in range(32))
                put(data, blk)
                descs.append(struct.pack('<QQQII', b * BLOCK, rel(data), data, 0x02, mask))
                stats['overlay'] += 1
            else:
                put(data, o)
                descs.append(struct.pack('<QQQII', b * BLOCK, rel(data), data, 0, 0))
                stats['regular'] += 1
        for k, off in enumerate(lists):
            nxt = lists[k + 1] if k + 1 < nlists else 0
            part = descs[k * a.list_entries:(k + 1) * a.list_entries]
            put(off, block_header(3, rel(off), off, nxt) + b''.join(part))
        end = alloc(0)
        put(ranges, block_header(5, rel(ranges), ranges, 0) + struct.pack('<QQQ', base, 0, end - base))

        e2 = struct.pack('<QQ', 2, size) + guid + struct.pack('<QQQ', i + 1, 0x40, FILETIME_BASE + i * DAY)
        e3 = (struct.pack('<QQ', 3, lists[0]) + guid
              + struct.pack('<QQQQQQQ', header, ranges, bitmap, 0, end - base, prev, 0))
        entries.append((e2.ljust(128, b'\0'), e3.ljust(128, b'\0')))
        print(f'Store {i + 1}: {len(changed)} blocks ({stats}), {nlists} list blocks, '
              f'{len(used[i])} used, range {base}..{end}')

    cat = bytearray(block_header(2, 0, catalog, 0))
    for k, (e2, e3) in enumerate(reversed(entries)):
        cat += e2 + e3
        if k == 0:
            cat += struct.pack('<Q', 1).ljust(128, b'\0')
    put(catalog, bytes(cat))
    # Volume-Header
    hdr = (VSS_ID + struct.pack('<IIQQQQQ', 1, 1, 0x1E00, 0, 0, catalog, 0)
           + uuid.UUID(int=0xA0).bytes_le + uuid.UUID(int=0xA0).bytes_le)
    assert not any(out[0x1E00:0x2000]), 'volume header location not empty'
    out[0x1E00:0x1E00 + len(hdr)] = hdr
    open(a.out, 'wb').write(out)

    verify(bytes(out), states, used, ntfs_blocks)


def verify(img, states, used, ntfs_blocks):
    """Reads back every shadow copy (own simple resolver) and compares all NTFS blocks in use
    at the time with the state."""
    assert img[0x1E00:0x1E10] == VSS_ID
    catalog = struct.unpack_from('<Q', img, 0x1E00 + 48)[0]
    snaps, locs = [], {}
    for k in range(HDR, BLOCK, 128):
        e = img[catalog + k:catalog + k + 128]
        t = struct.unpack_from('<Q', e)[0]
        if t == 2:
            snaps.append((struct.unpack_from('<Q', e, 48)[0], e[16:32]))
        elif t == 3:
            locs[e[16:32]] = struct.unpack_from('<Q', e, 8)[0]
    snaps.sort()
    maps = []
    for _, guid in snaps:
        m, off = {}, locs[guid]
        while off:
            assert img[off:off + 16] == VSS_ID and struct.unpack_from('<I', img, off + 20)[0] == 3
            for k in range(HDR, BLOCK, 32):
                orig, _, data, flags, bm = struct.unpack_from('<QQQII', img, off + k)
                if data:
                    m[orig] = (data, bm if flags & 2 else 0xFFFFFFFF)
            off = struct.unpack_from('<Q', img, off + 40)[0]
        maps.append(m)
    for i, state in enumerate(states[:-1]):
        for b in sorted(x for x in used[i] if x < ntfs_blocks):
            o = b * BLOCK
            got = bytearray()
            for part in range(32):
                src = o + part * 512
                for j, m in enumerate(maps[i:]):
                    # overlays only in the store itself
                    if o in m and (m[o][1] >> part & 1) and (j == 0 or m[o][1] == 0xFFFFFFFF):
                        src = m[o][0] + part * 512
                        break
                got += img[src:src + 512]
            want = bytearray(state[o:o + BLOCK])
            if b == 0:
                # The volume header was only added by the generator.
                want[0x1E00:0x2000] = got[0x1E00:0x2000]
            if got != want:
                sys.exit(f'self-check: shadow copy {i + 1}, block {b} differs')
    print('self-check ok')


if __name__ == '__main__':
    main()
