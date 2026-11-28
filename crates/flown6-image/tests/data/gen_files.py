#!/usr/bin/env python3
"""Creates synthetic archives (tar, tar.gz, zip) and backups (iTunes, adb) for tests.
Usage: gen_files.py <output directory>  (creates archive/ and backup/)"""
import hashlib, io, os, plistlib, sqlite3, struct, sys, tarfile, zipfile, zlib

out = sys.argv[1]
os.makedirs(f'{out}/archive', exist_ok=True)
os.makedirs(f'{out}/backup', exist_ok=True)
MT = 1790000000

# ---------- tar / tar.gz ----------
def tar_bytes(compress):
    bio = io.BytesIO()
    mode = 'w:gz' if compress else 'w'
    with tarfile.open(fileobj=bio, mode=mode, format=tarfile.PAX_FORMAT) as t:
        def add(name, data, typ=tarfile.REGTYPE, link='', pax=None):
            ti = tarfile.TarInfo(name); ti.type = typ; ti.linkname = link; ti.mtime = MT
            ti.size = len(data) if typ == tarfile.REGTYPE else 0
            if pax: ti.pax_headers = pax
            t.addfile(ti, io.BytesIO(data) if typ == tarfile.REGTYPE else None)
        add('private/var/mobile', b'', tarfile.DIRTYPE)
        add('private/var/mobile/Library/SMS/sms.db', b'SQLite format 3\x00 synthetic',
            pax={'mtime': '1790000123.5', 'atime': '1790000200', 'ctime': '1790000300'})
        add('./data/x.txt', b'x-inhalt\n')
        add('../evil.txt', b'darf nicht erscheinen')
        add('link', b'', tarfile.SYMTYPE, '/etc/passwd')
        add('hl.txt', b'', tarfile.LNKTYPE, 'data/x.txt')
        add('hl_out', b'', tarfile.LNKTYPE, '../nope')
        add('dup.txt', b'first')
        add('dup.txt', b'second')
        add('big.bin', bytes(range(256)) * 40)
    return bio.getvalue()
open(f'{out}/archive/ffs.tar', 'wb').write(tar_bytes(False))
open(f'{out}/archive/ffs.tar.gz', 'wb').write(tar_bytes(True))

# ---------- zip ----------
with zipfile.ZipFile(f'{out}/archive/ffs.zip', 'w') as z:
    zi = zipfile.ZipInfo('filesystem1/private/var/mobile/a.txt', (2026, 10, 28, 12, 34, 56)); zi.compress_type = zipfile.ZIP_DEFLATED
    z.writestr(zi, b'deflated ' * 100)
    zi = zipfile.ZipInfo('stored.bin', (2020, 1, 2, 3, 4, 6)); zi.compress_type = zipfile.ZIP_STORED
    zi.extra = struct.pack('<HHBI', 0x5455, 5, 1, MT)   # Extended Timestamp (mtime)
    z.writestr(zi, bytes(range(256)))
    z.writestr(zipfile.ZipInfo('../evil.txt'), b'nein')
    z.writestr(zipfile.ZipInfo('dir/'), b'')
    zi = zipfile.ZipInfo('symlink'); zi.external_attr = (0o120777 << 16); zi.create_system = 3
    z.writestr(zi, b'/etc/passwd')

# ---------- iTunes / Finder ----------
def mbfile(size, mtime, inode):
    objs = ['$null', {'$class': plistlib.UID(2), 'Size': size, 'LastModified': mtime, 'Birth': mtime - 100,
            'LastStatusChange': mtime + 5, 'InodeNumber': inode, 'Mode': 0o100644, 'Flags': 0, 'ProtectionClass': 3},
            {'$classname': 'MBFile', '$classes': ['MBFile', 'NSObject']}]
    return plistlib.dumps({'$version': 100000, '$archiver': 'NSKeyedArchiver', '$top': {'root': plistlib.UID(1)},
                           '$objects': objs}, fmt=plistlib.FMT_BINARY)

FILES = [
    ('HomeDomain', 'Library/SMS/sms.db', b'synthetic sms db'),
    ('AppDomain-com.example.app', 'Documents/data.json', b'{"a": 1}'),
    ('AppDomainGroup-group.com.example', 'Library/x.plist', b'<plist/>'),
    ('AppDomainPlugin-com.example.app.widget', 'Library/w.txt', b'w'),
    ('WirelessDomain', 'Library/Preferences/com.apple.commcenter.plist', b'cc'),
    ('CameraRollDomain', 'Media/DCIM/100APPLE/IMG_0001.JPG', b'\xff\xd8\xff synthetic'),
    ('SystemPreferencesDomain', 'SystemConfiguration/preferences.plist', b'p'),
    ('KeychainDomain', 'keychain-backup.plist', b'k'),
    ('ManagedPreferencesDomain', 'mobile/x.plist', b'm'),
    ('UnknownFancyDomain', 'a/b.txt', b'u'),
]
def sha1(s): return hashlib.sha1(s.encode()).hexdigest()

def manifest_plist(d, enc):
    plistlib.dump({'IsEncrypted': enc, 'Version': '10.0', 'Lockdown': {'ProductVersion': '17.0'}},
                  open(f'{d}/Manifest.plist', 'wb'), fmt=plistlib.FMT_BINARY)

d = f'{out}/backup/itunes_db'; os.makedirs(d, exist_ok=True); manifest_plist(d, False)
db = sqlite3.connect(f'{d}/Manifest.db')
db.execute('CREATE TABLE Files (fileID TEXT PRIMARY KEY, domain TEXT, relativePath TEXT, flags INTEGER, file BLOB)')
db.execute('CREATE TABLE Properties (key TEXT PRIMARY KEY, value BLOB)')
for i, (dom, rel, data) in enumerate(FILES):
    fid = sha1(f'{dom}-{rel}')
    os.makedirs(f'{d}/{fid[:2]}', exist_ok=True); open(f'{d}/{fid[:2]}/{fid}', 'wb').write(data)
    db.execute('INSERT INTO Files VALUES (?,?,?,?,?)', (fid, dom, rel, 1, mbfile(len(data), MT + i, 1000 + i)))
db.execute('INSERT INTO Files VALUES (?,?,?,?,?)', (sha1('HomeDomain-Library'), 'HomeDomain', 'Library', 2, mbfile(0, MT, 1)))
db.execute('INSERT INTO Files VALUES (?,?,?,?,?)', (sha1('HomeDomain-ln'), 'HomeDomain', 'ln', 4, mbfile(0, MT, 2)))
db.execute('INSERT INTO Files VALUES (?,?,?,?,?)', (sha1('HomeDomain-missing'), 'HomeDomain', 'missing.txt', 1, mbfile(3, MT, 3)))
db.execute('INSERT INTO Files VALUES (?,?,?,?,?)', (sha1('HomeDomain-../x'), 'HomeDomain', '../escape', 1, mbfile(1, MT, 4)))
db.commit(); db.close()

# iOS < 10: Manifest.mbdb, files flat as <sha1>
d = f'{out}/backup/itunes_mbdb'; os.makedirs(d, exist_ok=True); manifest_plist(d, False)
def s(x): return b'\xff\xff' if x is None else struct.pack('>H', len(x)) + x
rec = b'mbdb\x05\x00'
for i, (dom, rel, data) in enumerate(FILES[:3]):
    rec += s(dom.encode()) + s(rel.encode()) + s(None) + s(None) + s(None)
    rec += struct.pack('>HQIIIIIQBB', 0o100644, 500 + i, 501, 501, MT + i, MT + 1, MT + 2, len(data), 3, 1)
    rec += s(b'prop') + s(b'val')
    open(f'{d}/{sha1(f"{dom}-{rel}")}', 'wb').write(data)
rec += s(b'HomeDomain') + s(b'Library') + s(None) + s(None) + s(None)
rec += struct.pack('>HQIIIIIQBB', 0o040755, 1, 501, 501, MT, MT, MT, 0, 0, 0)
open(f'{d}/Manifest.mbdb', 'wb').write(rec)

d = f'{out}/backup/itunes_encrypted'; os.makedirs(d, exist_ok=True); manifest_plist(d, True)
open(f'{d}/Manifest.db', 'wb').write(os.urandom(0) + b'\x8a' * 4096)

# ---------- Android adb backup ----------
def adb_tar():
    bio = io.BytesIO()
    with tarfile.open(fileobj=bio, mode='w', format=tarfile.USTAR_FORMAT) as t:
        for name, data in [('apps/com.example.app/_manifest', b'1\ncom.example.app\n'),
                           ('apps/com.example.app/db/notes.db', b'SQLite format 3\x00 notes'),
                           ('apps/com.example.app/sp/prefs.xml', b'<map/>'),
                           ('apps/com.example.app/f/file.txt', b'f'),
                           ('apps/com.example.app/r/app_webview/x', b'r'),
                           ('apps/com.example.app/c/cache.bin', b'c'),
                           ('apps/com.example.app/ef/ext.txt', b'ef'),
                           ('apps/com.example.app/k/keyvalue', b'k'),
                           ('shared/0/DCIM/img.jpg', b'\xff\xd8'),
                           ('apps/../../evil', b'x')]:
            ti = tarfile.TarInfo(name); ti.size = len(data); ti.mtime = MT
            t.addfile(ti, io.BytesIO(data))
    return bio.getvalue()
tb = adb_tar()
open(f'{out}/backup/adb_compressed.ab', 'wb').write(b'ANDROID BACKUP\n5\n1\nnone\n' + zlib.compress(tb, 9))
open(f'{out}/backup/adb_plain.ab', 'wb').write(b'ANDROID BACKUP\n1\n0\nnone\n' + tb)
open(f'{out}/backup/adb_encrypted.ab', 'wb').write(
    b'ANDROID BACKUP\n5\n1\nAES-256\n' + b'00' * 32 + b'\n' + b'11' * 32 + b'\n10000\n' + b'22' * 16 + b'\n' + b'33' * 64 + b'\n' + bytes(64))
