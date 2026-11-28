//! Hardening against broken input: every artifact parser that reads file content from images gets
//! damaged variants of real formats (truncation, bit flips with a fixed seed, zeroed and
//! 0xFF ranges, length fields set to 0/u32::MAX) and pure random bytes with a matching signature.
//! Expectation: no panic, every input finishes quickly.

use flown6_engine::{
    abx, cbor, crashdump, crypto, encrypted, ese, evtx, heif, keychain, lnk, mdplist, pe, postbox,
    prefetch, proto, registry, shellbags, shimcache, textcodec, time, typedstream, wal,
};
use std::io::Cursor;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Fast deterministic randomness (xorshift64*), without an external crate.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }
}

/// Damaged variants of a valid input.
fn mutations(seed: &[u8], n: usize, salt: u64) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ salt.wrapping_mul(0x1000_0000_01B3));
    let len = seed.len();
    // Truncate at many positions.
    let steps = 24.min(len.max(1));
    for i in 0..steps {
        out.push(seed[..len * i / steps].to_vec());
    }
    for _ in 0..n {
        let mut m = seed.to_vec();
        if m.is_empty() {
            break;
        }
        match rng.below(5) {
            0 => {
                for _ in 0..1 + rng.below(8) {
                    let i = rng.below(m.len());
                    m[i] ^= 1 << rng.below(8);
                }
            }
            1 => {
                let a = rng.below(m.len());
                let b = (a + 1 + rng.below(64)).min(m.len());
                m[a..b].fill(0);
            }
            2 => {
                let a = rng.below(m.len());
                let b = (a + 1 + rng.below(64)).min(m.len());
                m[a..b].fill(0xFF);
            }
            3 => {
                // Overwrite length field/offset.
                let v: [u8; 4] = match rng.below(4) {
                    0 => [0; 4],
                    1 => [0xFF; 4],
                    2 => 0x7FFF_FFFFu32.to_le_bytes(),
                    _ => (rng.next() as u32 % 0x10000).to_le_bytes(),
                };
                let a = rng.below(m.len()) & !3;
                for (k, b) in v.iter().enumerate() {
                    if let Some(x) = m.get_mut(a + k) {
                        *x = *b;
                    }
                }
            }
            _ => {
                // Copy a range into itself (self-references, duplicate structures).
                let a = rng.below(m.len());
                let b = rng.below(m.len());
                let l = rng.below(256).min(m.len() - a).min(m.len() - b);
                let tmp = m[a..a + l].to_vec();
                m[b..b + l].copy_from_slice(&tmp);
            }
        }
        out.push(m);
    }
    // Random bytes after the signature.
    for k in 0..8 {
        let head = 16.min(len);
        let mut m = seed[..head].to_vec();
        for _ in 0..(64 << k).min(64 * 1024) {
            m.push(rng.next() as u8);
        }
        out.push(m);
    }
    out
}

/// Runs `f` for every variant; panics and slow cases are collected.
fn check(name: &str, inputs: &[Vec<u8>], f: &dyn Fn(&[u8])) -> Vec<String> {
    let mut bad = Vec::new();
    for (i, d) in inputs.iter().enumerate() {
        let t = Instant::now();
        let r = catch_unwind(AssertUnwindSafe(|| f(d)));
        let el = t.elapsed();
        if let Err(e) = r {
            let msg = e
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_default();
            bad.push(format!("{name}[{i}] Panic: {msg}"));
            if bad.len() > 3 {
                break;
            }
        } else if el > Duration::from_secs(2) {
            bad.push(format!("{name}[{i}] slow: {el:?}"));
        }
    }
    bad
}

fn fixture(rel: &str) -> Vec<u8> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../catalog/fixtures")
        .join(rel);
    std::fs::read(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn run(all: &mut Vec<String>, name: &str, seed: &[u8], n: usize, f: &dyn Fn(&[u8])) {
    let salt = name
        .bytes()
        .fold(0u64, |a, b| a.wrapping_mul(31).wrapping_add(b as u64));
    all.extend(check(name, &mutations(seed, n, salt), f));
}

fn n() -> usize {
    std::env::var("HARDENING_N")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(300)
}

fn prev_hook() {
    std::panic::set_hook(Box::new(|_| {}));
}

#[test]
fn windows_parsers_survive_corruption() {
    prev_hook();
    let mut all = Vec::new();
    let n = n();
    let evtx_seed =
        fixture("Microsoft.Windows.EventLog/seed/Windows/System32/winevt/Logs/System.evtx");
    run(&mut all, "evtx", &evtx_seed, n, &|d| {
        let mut c = 0;
        evtx::events(d, &mut |_| c += 1);
    });
    for hive in [
        "Microsoft.Windows.Registry/seed/Windows/System32/config/SYSTEM",
        "Microsoft.Windows.Shimcache/seed/Windows/System32/config/SYSTEM",
        "Microsoft.Windows.Shellbags/seed/Users/quorvin/AppData/Local/Microsoft/Windows/UsrClass.dat",
        "Microsoft.Windows.Registry/seed/Users/quorvin/NTUSER.DAT",
    ] {
        let seed = fixture(hive);
        run(&mut all, "registry", &seed, n, &|d| {
            if let Some(h) = registry::Hive::open(d) {
                h.walk(&mut |k| {
                    for v in &k.values {
                        let _ = shimcache::parse(&v.raw);
                        let _ = shellbags::item_name(&v.raw);
                        let _ = shellbags::pidl_path(&v.raw);
                    }
                });
                let _ = h.current_control_set();
            }
            let _ = registry::recover(d, &[d]);
        });
    }
    for l in [
        "Microsoft.Windows.Shell/seed/Users/quorvin/AppData/Roaming/Microsoft/Windows/Recent/tides.xlsx.lnk",
        "Microsoft.Windows.Shell/seed/Users/quorvin/AppData/Roaming/Microsoft/Windows/Recent/AutomaticDestinations/9b9cdc69c1c24e2b.automaticDestinations-ms",
    ] {
        let seed = fixture(l);
        run(&mut all, "lnk", &seed, n, &|d| {
            let _ = lnk::parse(d);
            if let Ok(st) = lnk::cfb_streams(d) {
                for s in st {
                    let _ = lnk::parse(&s.data);
                    let _ = lnk::destlist(&s.data);
                }
            }
            let _ = lnk::destlist(d);
        });
    }
    for pf in [
        "Microsoft.Windows.Prefetch/seed/Windows/Prefetch/CMD.EXE-0BD30981.pf",
        "Microsoft.Windows.Prefetch/seed/Windows/Prefetch/LANTERNSVC.EXE-5A1E2D3C.pf",
    ] {
        let seed = fixture(pf);
        run(&mut all, "prefetch", &seed, n, &|d| {
            let _ = prefetch::parse(d);
            if let Ok(x) = prefetch::decompress(d) {
                let _ = prefetch::parse(&x);
            }
        });
        if let Ok(plain) = prefetch::decompress(&seed) {
            run(&mut all, "prefetch-plain", &plain, n, &|d| {
                let _ = prefetch::parse(d);
            });
        }
    }
    for dmp in [
        "Microsoft.Windows.CrashDumps/seed/Windows/Minidump/101926-6011-01.dmp",
        "Microsoft.Windows.CrashDumps/seed/Users/quorvin/AppData/Local/CrashDumps/kites.exe.4242.dmp",
    ] {
        let seed = fixture(dmp);
        run(&mut all, "crashdump", &seed, n, &|d| {
            let _ = crashdump::parse(&mut d.to_vec());
        });
    }
    for exe in [
        "filesystem/seed/Windows/System32/Magnify.exe",
        "filesystem/seed/Windows/System32/kitecmd.exe",
    ] {
        let seed = fixture(exe);
        run(&mut all, "pe", &seed, n, &|d| {
            let _ = pe::version_info(&mut d.to_vec());
            let _ = encrypted::detect(&mut d.to_vec());
        });
    }
    let srum = fixture("Microsoft.Windows.SRUM/seed/Windows/System32/sru/SRUDB.dat");
    run(&mut all, "ese", &srum, n / 3, &|d| {
        if let Ok(mut db) = ese::Ese::open(Cursor::new(d.to_vec())) {
            let names: Vec<String> = db.tables().iter().map(|t| t.name.clone()).collect();
            for t in names {
                let _ = db.rows(&t, &mut |_| {});
            }
        }
        let _ = ese::decompress(d.get(..512).unwrap_or(d));
    });
    let _ = std::panic::take_hook();
    assert!(all.is_empty(), "{}", all.join("\n"));
}

#[test]
fn apple_and_generic_parsers_survive_corruption() {
    prev_hook();
    let mut all = Vec::new();
    let n = n();
    // Binary plists (including NSKeyedArchiver) via the plist crate and mdplist.
    let mut plists = Vec::new();
    for e in walk(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../catalog/fixtures")) {
        if let Ok(b) = std::fs::read(&e)
            && b.starts_with(b"bplist")
            && b.len() < 200_000
        {
            plists.push(b);
        }
    }
    for p in plists.iter().take(12) {
        run(&mut all, "mdplist", p, n, &|d| {
            let _ = mdplist::decode(d);
            let _ = plist::Value::from_reader(Cursor::new(d));
            let _ = keychain::Keychain::parse(d);
        });
    }
    let md = mdplist::encode_dict(&[("a", mdplist::Enc::Text("x"))]);
    run(&mut all, "mdplist-enc", &md, n, &|d| {
        let _ = mdplist::decode(d);
    });
    // Protobuf/CBOR/Postbox/typedstream: randomness and nesting.
    let mut pb = Vec::new();
    let mut inner = Vec::new();
    proto::write_field(1, proto::Wire::Varint(150), &mut inner);
    proto::write_field(2, proto::Wire::Len(b"hallo welt"), &mut inner);
    proto::write_field(3, proto::Wire::Len(&inner), &mut pb);
    proto::write_field(4, proto::Wire::I64(7), &mut pb);
    run(&mut all, "proto", &pb, n, &|d| {
        let p = proto::decode(d);
        let _ = p.to_json();
        let _ = p.to_plain();
        let _ = proto::parse_fields(d);
    });
    // Deep nesting.
    let mut deep = b"x".to_vec();
    for _ in 0..5000 {
        let mut o = Vec::new();
        proto::write_field(1, proto::Wire::Len(&deep), &mut o);
        deep = o;
    }
    all.extend(check("proto-deep", &[deep], &|d| {
        let p = proto::decode(d);
        let _ = p.to_json();
    }));
    let cb = vec![
        0xA2, 0x61, b'a', 0x01, 0x61, b'b', 0x82, 0x02, 0x63, b'x', b'y', b'z',
    ];
    run(&mut all, "cbor", &cb, n, &|d| {
        let _ = cbor::decode(d);
    });
    all.extend(check(
        "cbor-deep",
        &[
            vec![0x81; 200_000],
            vec![0xA1; 200_000],
            vec![0xD8; 200_000],
        ],
        &|d| {
            let _ = cbor::decode(d);
        },
    ));
    all.extend(check(
        "cbor-len",
        &[
            vec![0x9B, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF],
            vec![0x5B, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF],
        ],
        &|d| {
            let _ = cbor::decode(d);
        },
    ));
    let mut rnd = Rng(42);
    let random: Vec<Vec<u8>> = (0..400)
        .map(|i| (0..(i * 7) % 2048).map(|_| rnd.next() as u8).collect())
        .collect();
    all.extend(check("random", &random, &|d| {
        let _ = postbox::decode_object(d);
        let _ = postbox::decode_message(d);
        let _ = typedstream::text(d);
        let _ = abx::to_xml(d);
        let _ = heif::hevc_stream(d);
        let _ = wal::parse(d);
        let _ = cbor::decode(d);
        let _ = mdplist::decode(d);
        let _ = crypto::parse("x.gpg", d);
        let _ = crypto::parse("x.aes", d);
        let _ = crypto::parse("FVE.BEK", d);
        let _ = lnk::parse(d);
        let _ = shimcache::parse(d);
        let _ = prefetch::parse(d);
        let _ = prefetch::decompress(d);
        let _ = ese::decompress(d);
        let _ = evtx::events(d, &mut |_| {});
        let _ = shellbags::pidl_path(d);
        let s = String::from_utf8_lossy(d);
        let _ = textcodec::url_decode(&s);
        let _ = textcodec::html_unescape(&s);
        let _ = time::parse_iso(&s);
        let _ = time::parse_clf(&s);
        let _ = time::parse_offset(&s);
    }));
    for (name, sig) in [
        ("abx", &b"ABX\0"[..]),
        ("typedstream", b"\x04\x0bstreamtyped\x81\xe8\x03\x84\x01@\x84\x84\x84\x12NSAttributedString\x00\x84\x84\x08NSObject\x00\x85\x92\x84\x84\x84\x08NSString\x01\x94\x84\x01+\x05hallo"),
        ("heif", b"\0\0\0\x18ftypheic\0\0\0\0mif1heic\0\0\x01\0meta\0\0\0\0"),
        ("wal", b"\x37\x7f\x06\x82\0\x2d\xe2\x18\0\0\x10\0\0\0\0\0"),
        ("evtx", b"ElfFile\0"),
        ("postbox", b"\x01\x00\x00\x00"),
        ("gpg", b"\x99\x01\x0d\x04"),
    ] {
        run(&mut all, name, sig, n, &|d| {
            let _ = abx::to_xml(d);
            let _ = typedstream::text(d);
            let _ = heif::hevc_stream(d);
            let _ = wal::parse(d);
            let _ = evtx::events(d, &mut |_| {});
            let _ = postbox::decode_object(d);
            let _ = postbox::decode_message(d);
            let _ = crypto::parse("pubring.gpg", d);
        });
    }
    // Extractor parsers with a public interface.
    use flown6_engine::extract::{email, plist as xplist, segb, xml};
    for f in [
        "com.apple.biome/18.0/private/var/mobile/Library/Biome/streams/restricted/Text.InputSession/local/815000000000010",
        "com.apple.biome/18.0/private/var/db/biome/streams/restricted/Device.ScreenLocked/local/815000000000006",
    ] {
        run(&mut all, "segb", &fixture(f), n, &|d| {
            let _ = segb::parse(d);
            let _ = segb::parse_tree(d);
        });
    }
    for f in [
        "com.apple.mobilemail/18.0/private/var/mobile/Library/Mail/MessageData/2/full.emlx",
        "org.mozilla.thunderbird/seed/home/quorvin/.thunderbird/q1w2e3r4.default-release/ImapMail/imap.example.invalid/INBOX",
    ] {
        run(&mut all, "email", &fixture(f), n / 2, &|d| {
            let (m, _) = email::split_emlx(d);
            let _ = email::parse_message(m);
            for (_, m) in email::mbox_messages(d) {
                let _ = email::parse_message(m);
            }
        });
    }
    run(
        &mut all,
        "xml",
        &fixture("android/seed/data/system/packages.xml"),
        n / 2,
        &|d| {
            let _ = xml::parse_xml(d);
        },
    );
    for p in plists.iter().take(12) {
        run(&mut all, "plist-extract", p, n / 2, &|d| {
            if let Ok(v) = xplist::parse_plist(d) {
                let _ = xplist::resolve_keyed_archive(&v);
            }
            let _ = flown6_engine::extract::mdplist::scan(d);
        });
    }
    let _ = std::panic::take_hook();
    assert!(all.is_empty(), "{}", all.join("\n"));
}

#[test]
fn absurd_timestamps_do_not_panic() {
    prev_hook();
    let mut bad = Vec::new();
    let nums = [
        "0",
        "-1",
        "1e308",
        "-1e308",
        "NaN",
        "inf",
        "-inf",
        "9223372036854775807",
        "-9223372036854775808",
        "18446744073709551615",
        "1.7976931348623157e308",
        "4.9e-324",
        "170141183460469231731687303715884105727",
    ];
    for f in all_formats() {
        for s in nums {
            let r = catch_unwind(|| {
                if let Some(n) = time::Num::parse(s)
                    && let Ok(ns) = time::epoch_to_ns(f, n)
                {
                    let _ = time::format_iso(ns);
                    let _ = time::ns_to_epoch(f, ns);
                }
            });
            if r.is_err() {
                bad.push(format!("{f:?} {s}"));
            }
        }
    }
    for ns in [
        i128::MIN,
        i128::MAX,
        i64::MIN as i128,
        i64::MAX as i128,
        0,
        -1,
    ] {
        if catch_unwind(|| time::format_iso(ns)).is_err() {
            bad.push(format!("format_iso {ns}"));
        }
        for f in all_formats() {
            if catch_unwind(|| time::ns_to_epoch(f, ns)).is_err() {
                bad.push(format!("ns_to_epoch {f:?} {ns}"));
            }
        }
    }
    for z in [i64::MIN, i64::MAX, i64::MIN / 2, i64::MAX / 2] {
        if catch_unwind(|| time::civil_from_days(z)).is_err() {
            bad.push(format!("civil_from_days {z}"));
        }
        if catch_unwind(|| time::year_month(z)).is_err() {
            bad.push(format!("year_month {z}"));
        }
        if catch_unwind(|| time::days_from_civil(z, 13, 40)).is_err() {
            bad.push(format!("days_from_civil {z}"));
        }
    }
    for ft in [0, u64::MAX, i64::MAX as u64] {
        if catch_unwind(|| evtx::filetime_iso(ft)).is_err() {
            bad.push(format!("filetime_iso {ft}"));
        }
    }
    for s in [
        "99999999999-01-01T00:00:00Z",
        "2020-13-45T99:99:99+99:99",
        "-0001-01-01T00:00:00.9999999999999999999Z",
        "2020-01-01T00:00:00+",
        "[01/Foo/2020:00:00:00 +0000]",
        "+99999",
        "-99:99",
        "2020-02-30",
        "9999-12-31T23:59:59.999999999999999999999999999999Z",
    ] {
        let r = catch_unwind(|| {
            let _ = time::parse_iso(s);
            let _ = time::parse_clf(s);
            let _ = time::parse_offset(s);
        });
        if r.is_err() {
            bad.push(format!("parse {s}"));
        }
    }
    let _ = std::panic::take_hook();
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

fn all_formats() -> Vec<flown6_catalog::DatetimeFormat> {
    flown6_catalog::DatetimeFormat::ALL.to_vec()
}

fn walk(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}
