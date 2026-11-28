#!/usr/bin/env python3
"""Minimal AFF4 writer following the AFF4 standard v1.0 (aff4.org) for test data.

Creates several volumes (zip) from a raw image:
  aff4_snappy.aff4   ImageStream (snappy) directly as the image, map covers everything
  aff4_lz4_map.aff4  map with aff4:Zero for zero blocks, stream only with allocated blocks (lz4)
  aff4_deflate.aff4  deflate (rfc1951), two bevies
  aff4_zlib.aff4     zlib
  aff4_none.aff4     uncompressed (NullCompressor)
Usage: gen_aff4.py <raw> <output directory>
"""
import struct, sys, zipfile, zlib, os
import snappy, lz4.block

raw = open(sys.argv[1], 'rb').read()
out = sys.argv[2]
CHUNK = 32768
COMP = {
    'snappy': ('http://code.google.com/p/snappy/', lambda b: snappy.compress(b)),
    'lz4': ('https://code.google.com/p/lz4/', lambda b: lz4.block.compress(b, store_size=False)),
    'deflate': ('https://tools.ietf.org/html/rfc1951', lambda b: zlib.compress(b, 9)[2:-4]),
    'zlib': ('http://www.gzip.org/zlib/', lambda b: zlib.compress(b, 9)),
    'none': ('http://aff4.org/Schema#NullCompressor', lambda b: b),
}

def enc(urn):
    return urn.replace(':', '%3A').replace('/', '%2F', 2)

def write(name, comp, data, map_mode, per_bevy):
    vol = 'aff4://00000000-0000-4000-8000-0000000000%02d' % len(name)
    img = 'aff4://11111111-0000-4000-8000-000000000001'
    stream = 'aff4://22222222-0000-4000-8000-000000000002'
    mapurn = 'aff4://33333333-0000-4000-8000-000000000003'
    uri, fn = COMP[comp]
    # map entries (mappedOffset, length, targetOffset, targetId)
    entries, payload = [], bytearray()
    if map_mode == 'sparse':
        blk = 65536
        for off in range(0, len(data), blk):
            b = data[off:off+blk]
            if b.count(0) == len(b):
                entries.append((off, len(b), off, 1))
            else:
                entries.append((off, len(b), len(payload), 0)); payload += b
    else:
        entries.append((0, len(data), 0, 0)); payload = bytearray(data)
    # merge contiguous entries with the same target
    merged = []
    for e in entries:
        if merged and merged[-1][3] == e[3] and merged[-1][0]+merged[-1][1] == e[0] and (e[3] == 1 or merged[-1][2]+merged[-1][1] == e[2]):
            m = merged.pop(); merged.append((m[0], m[1]+e[1], m[2], m[3]))
        else:
            merged.append(e)
    z = zipfile.ZipFile(os.path.join(out, name), 'w', zipfile.ZIP_STORED)
    z.comment = vol.encode()
    nchunks = (len(payload) + CHUNK - 1) // CHUNK
    for bevy in range((nchunks + per_bevy - 1) // per_bevy):
        bdata, idx = bytearray(), bytearray()
        for c in range(bevy*per_bevy, min(nchunks, (bevy+1)*per_bevy)):
            chunk = bytes(payload[c*CHUNK:(c+1)*CHUNK])
            cc = fn(chunk)
            if len(cc) >= len(chunk):
                cc = chunk
            idx += struct.pack('<QI', len(bdata), len(cc)); bdata += cc
        z.writestr('%s/%08d' % (enc(stream), bevy), bytes(bdata))
        z.writestr('%s/%08d.index' % (enc(stream), bevy), bytes(idx))
    z.writestr('%s/map' % enc(mapurn), b''.join(struct.pack('<QQQI', *e) for e in merged))
    z.writestr('%s/idx' % enc(mapurn), (stream + '\n' + 'http://aff4.org/Schema#Zero\n').encode())
    ttl = f'''@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
@prefix aff4: <http://aff4.org/Schema#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .

<{img}>
    a aff4:DiskImage, aff4:Image ;
    aff4:size "{len(data)}"^^xsd:long ;
    aff4:dataStream <{mapurn}> ;
    aff4:sectorCount "{len(data)//512}"^^xsd:long .

<{mapurn}>
    a aff4:Map ;
    aff4:size "{len(data)}"^^xsd:long ;
    aff4:dependentStream <{stream}> ;
    aff4:stored <{vol}> ;
    aff4:target <{img}> .

<{stream}>
    a aff4:ImageStream ;
    aff4:chunkSize "{CHUNK}"^^xsd:int ;
    aff4:chunksInSegment "{per_bevy}"^^xsd:int ;
    aff4:compressionMethod <{uri}> ;
    aff4:size "{len(payload)}"^^xsd:long ;
    aff4:stored <{vol}> ;
    aff4:target <{img}> .

<{vol}>
    a aff4:ZipVolume ;
    aff4:contains <{img}>, <{mapurn}>, <{stream}> ;
    aff4:creationTime "2026-10-28T00:00:00Z"^^xsd:dateTime ;
    aff4:interface aff4:RandomAccessImageStream ;
    aff4:stored <file:///{name}> .
'''
    z.writestr('information.turtle', ttl.encode())
    z.writestr('version.txt', b'major=1\nminor=0\ntool=wombyte-testgen\n')
    z.writestr('container.description', vol.encode())
    z.close()

write('aff4_snappy.aff4', 'snappy', raw, 'full', 2048)
write('aff4_lz4_map.aff4', 'lz4', raw, 'sparse', 2048)
write('aff4_deflate.aff4', 'deflate', raw, 'full', 16)
write('aff4_zlib.aff4', 'zlib', raw, 'sparse', 2048)
write('aff4_none.aff4', 'none', raw[:262144], 'full', 4)
