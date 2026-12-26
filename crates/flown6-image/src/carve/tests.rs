use super::*;
use crate::MemDevice;
use std::io::Write;

const B: usize = 4096;

fn jpeg_bytes() -> Vec<u8> {
    jpeg_with(100, 80, &[])
}

/// JPEG with dimensions `w` × `h`; `extra` are additional segments directly after the SOI.
fn jpeg_with(w: u16, h: u16, extra: &[u8]) -> Vec<u8> {
    let mut v = vec![0xFF, 0xD8];
    v.extend(extra);
    v.extend([0xFF, 0xE0, 0, 16]);
    v.extend(b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0");
    v.extend([0xFF, 0xDB, 0, 67, 0]);
    v.extend([1u8; 64]);
    v.extend([0xFF, 0xC0, 0, 11, 8]);
    v.extend(h.to_be_bytes());
    v.extend(w.to_be_bytes());
    v.extend([1, 1, 0x11, 0]);
    // One Huffman table each for DC and AC (one code of length 1).
    for class in [0x00, 0x10] {
        v.extend([0xFF, 0xC4, 0, 20, class, 1]);
        v.extend([0u8; 16]);
    }
    v.extend([0xFF, 0xDA, 0, 8, 1, 1, 0, 0, 0x3F, 0]);
    // Entropy data with a stuffed 0xFF and a restart marker, across several blocks.
    for i in 0..9000u32 {
        v.push((i % 251) as u8);
        if i % 1000 == 0 {
            v.extend([0xFF, 0x00]);
        }
    }
    v.extend([0xFF, 0xD0, 0x12, 0x34]);
    v.extend([0xFF, 0xD9]);
    v
}

fn png_bytes() -> Vec<u8> {
    png_with(100, 80, &[0x78, 0x9C])
}

/// PNG with dimensions `w` × `h`; the IDAT stream starts with `zlib`.
fn png_with(w: u32, h: u32, zlib: &[u8]) -> Vec<u8> {
    fn chunk(v: &mut Vec<u8>, ty: &[u8; 4], data: &[u8]) {
        v.extend((data.len() as u32).to_be_bytes());
        v.extend(ty);
        v.extend(data);
        let mut h = crc32fast::Hasher::new();
        h.update(ty);
        h.update(data);
        v.extend(h.finalize().to_be_bytes());
    }
    let mut v = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = w.to_be_bytes().to_vec();
    ihdr.extend(h.to_be_bytes());
    ihdr.extend([8, 0, 0, 0, 0]);
    chunk(&mut v, b"IHDR", &ihdr);
    let mut data: Vec<u8> = (0..6000u32).map(|i| (i * 7) as u8).collect();
    data[..zlib.len()].copy_from_slice(zlib);
    chunk(&mut v, b"IDAT", &data);
    chunk(&mut v, b"IDAT", &data);
    chunk(&mut v, b"IEND", &[]);
    v
}

fn gif_bytes() -> Vec<u8> {
    gif_with(100, 80)
}

fn gif_with(w: u16, h: u16) -> Vec<u8> {
    let mut v = b"GIF89a".to_vec();
    v.extend(w.to_le_bytes());
    v.extend(h.to_le_bytes());
    v.extend([0x80, 0, 0]);
    v.extend([0, 0, 0, 255, 255, 255]);
    v.extend([0x21, 0xF9, 4, 0, 0, 0, 0, 0]);
    v.extend([0x21, 0xFE, 40]);
    v.extend([b'c'; 40]);
    v.push(0);
    v.extend([0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0]);
    v.extend([2, 2, 0x4C, 0x01, 0]);
    v.push(0x3B);
    v
}

fn bmp_bytes() -> Vec<u8> {
    let mut v = b"BM".to_vec();
    v.extend(70u32.to_le_bytes());
    v.extend([0; 4]);
    v.extend(54u32.to_le_bytes());
    v.extend(40u32.to_le_bytes());
    v.extend(2i32.to_le_bytes());
    v.extend(2i32.to_le_bytes());
    v.extend(1u16.to_le_bytes());
    v.extend(24u16.to_le_bytes());
    v.extend([0; 24]);
    v.extend([0x55; 16]);
    v
}

fn wav_bytes() -> Vec<u8> {
    let mut v = b"RIFF".to_vec();
    v.extend(136u32.to_le_bytes());
    v.extend(b"WAVEfmt ");
    v.extend(16u32.to_le_bytes());
    v.extend([1; 16]);
    v.extend(b"data");
    v.extend(100u32.to_le_bytes());
    v.extend([9; 100]);
    v
}

fn bx(ty: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
    v.extend(ty);
    v.extend(body);
    v
}

fn mp4_bytes(brand: &[u8; 4]) -> Vec<u8> {
    let mut ftyp = brand.to_vec();
    ftyp.extend([0, 0, 2, 0]);
    ftyp.extend(brand);
    let mut v = bx(b"ftyp", &ftyp);
    if brand == b"heic" {
        v.extend(heic_meta(640, 480));
        v.extend(bx(b"mdat", &[7; 5000]));
    } else {
        v.extend(bx(b"mdat", &[7; 5000]));
        let mut moov = bx(b"mvhd", &[0; 100]);
        moov.extend(bx(b"trak", &[0; 80]));
        v.extend(bx(b"moov", &moov));
    }
    v
}

/// `meta` of a HEIF image with `hdlr`, `iloc` and the dimensions in `iprp` › `ipco` › `ispe`.
fn heic_meta(w: u32, h: u32) -> Vec<u8> {
    let mut ispe = vec![0; 4];
    ispe.extend(w.to_be_bytes());
    ispe.extend(h.to_be_bytes());
    let mut meta = vec![0; 4];
    meta.extend(bx(
        b"hdlr",
        b"\0\0\0\0\0\0\0\0pict\0\0\0\0\0\0\0\0\0\0\0\0\0",
    ));
    meta.extend(bx(b"iloc", &[0; 16]));
    meta.extend(bx(b"iprp", &bx(b"ipco", &bx(b"ispe", &ispe))));
    bx(b"meta", &meta)
}

fn tiff_bytes() -> Vec<u8> {
    let mut v = b"II*\0".to_vec();
    v.extend(8u32.to_le_bytes());
    let entries: [(u16, u16, u32, u32); 4] = [
        (256, 3, 1, 4),
        (257, 3, 1, 4),
        (273, 4, 1, 62),
        (279, 4, 1, 48),
    ];
    v.extend((entries.len() as u16).to_le_bytes());
    for (tag, ty, n, val) in entries {
        v.extend(tag.to_le_bytes());
        v.extend(ty.to_le_bytes());
        v.extend(n.to_le_bytes());
        v.extend(val.to_le_bytes());
    }
    v.extend(0u32.to_le_bytes());
    assert_eq!(v.len(), 62);
    v.extend([3; 48]);
    v
}

fn pdf_bytes() -> Vec<u8> {
    let mut v = b"%PDF-1.4\n1 0 obj\n<< /Type /Catalog >>\nendobj\n".to_vec();
    v.extend(vec![b' '; 5000]);
    let xref = v.len();
    v.extend(b"xref\n0 2\n0000000000 65535 f \n0000000009 00000 n \ntrailer\n<< /Size 2 >>\n");
    v.extend(format!("startxref\n{xref}\n%%EOF\n").bytes());
    v
}

fn zip_bytes(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let opt =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, data) in files {
        w.start_file(*name, opt).unwrap();
        w.write_all(data).unwrap();
    }
    w.finish().unwrap().into_inner()
}

fn ole_bytes() -> Vec<u8> {
    let mut v = vec![0u8; 2048];
    v[..8].copy_from_slice(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]);
    v[24..26].copy_from_slice(&0x3Eu16.to_le_bytes());
    v[26..28].copy_from_slice(&3u16.to_le_bytes());
    v[28..30].copy_from_slice(&0xFFFEu16.to_le_bytes());
    v[30..32].copy_from_slice(&9u16.to_le_bytes());
    v[32..34].copy_from_slice(&6u16.to_le_bytes());
    v[44..48].copy_from_slice(&1u32.to_le_bytes());
    v[48..52].copy_from_slice(&1u32.to_le_bytes());
    v[68..72].copy_from_slice(&0xFFFF_FFFEu32.to_le_bytes());
    v[76..512].fill(0xFF);
    v[76..80].copy_from_slice(&0u32.to_le_bytes());
    // Sector 0: FAT, sector 1: directory, sector 2: data.
    v[512..1024].fill(0xFF);
    v[512..516].copy_from_slice(&0xFFFF_FFFDu32.to_le_bytes());
    v[516..520].copy_from_slice(&0xFFFF_FFFEu32.to_le_bytes());
    v[520..524].copy_from_slice(&0xFFFF_FFFEu32.to_le_bytes());
    for (i, name) in ["Root Entry", "WordDocument"].iter().enumerate() {
        let e = 1024 + i * 128;
        for (k, c) in name.encode_utf16().enumerate() {
            v[e + 2 * k..e + 2 * k + 2].copy_from_slice(&c.to_le_bytes());
        }
        let len = (name.len() as u16 + 1) * 2;
        v[e + 64..e + 66].copy_from_slice(&len.to_le_bytes());
    }
    v[1536..].fill(0x42);
    v
}

fn sqlite_bytes() -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("t.db");
    let c = rusqlite::Connection::open(&p).unwrap();
    c.execute_batch("CREATE TABLE t(a); INSERT INTO t VALUES ('x');")
        .unwrap();
    drop(c);
    std::fs::read(p).unwrap()
}

/// Places the files at block boundaries one after another, with one block of noise in between.
fn layout(files: &[Vec<u8>]) -> (Vec<u8>, Vec<u64>) {
    let noise: Vec<u8> = (0..B).map(|i| (i * 13 + 5) as u8 | 1).collect();
    let mut dev = noise.clone();
    let mut at = Vec::new();
    for f in files {
        at.push(dev.len() as u64);
        dev.extend(f);
        dev.resize(dev.len().div_ceil(B) * B, 0);
        dev.extend(&noise);
    }
    (dev, at)
}

/// Carving without the filter for small images (the test images are partly tiny).
fn run(dev: Vec<u8>, fragments: bool, threads: usize) -> Vec<Carved> {
    let opts = CarveOptions {
        fragments,
        threads,
        min_pixels: None,
    };
    run_opts(dev, &opts).0
}

fn run_opts(dev: Vec<u8>, opts: &CarveOptions) -> (Vec<Carved>, u64) {
    let len = dev.len() as u64;
    let free = FreeSpace::new(B as u32, vec![(0, len)], len);
    carve_counted(&MemDevice(dev), &free, opts, &[], None, &mut |_, _| {})
}

/// (offset, extension, complete) per find.
fn brief(found: &[Carved]) -> Vec<(u64, &'static str, bool)> {
    found
        .iter()
        .map(|c| (c.offset, c.ext, c.complete))
        .collect()
}

// Sample files from real tools (`tests/data/carve/generate.sh`).
const SEVENZ: &[u8] = include_bytes!("../../tests/data/carve/sample.7z");
const SEVENZ_STORE: &[u8] = include_bytes!("../../tests/data/carve/store.7z");
const RAR4: &[u8] = include_bytes!("../../tests/data/carve/r4.rar");
const RAR4_STORE: &[u8] = include_bytes!("../../tests/data/carve/r4store.rar");
const RAR4_ENC: &[u8] = include_bytes!("../../tests/data/carve/r4enc.rar");
const RAR5: &[u8] = include_bytes!("../../tests/data/carve/r5.rar");
const RAR5_ENC: &[u8] = include_bytes!("../../tests/data/carve/r5enc.rar");
const MKV: &[u8] = include_bytes!("../../tests/data/carve/sample.mkv");
const WEBM: &[u8] = include_bytes!("../../tests/data/carve/sample.webm");
const MKV_UNKNOWN: &[u8] = include_bytes!("../../tests/data/carve/unknown-size.mkv");
/// Main image with an MPF index and one follow-up image (Pillow, format MPO).
const MPF: &[u8] = include_bytes!("../../tests/data/carve/mpf.jpg");

/// EVTX after the format description (not a real log): header and `chunks` empty chunks.
fn evtx_bytes(chunks: u16, dirty: bool) -> Vec<u8> {
    let mut v = vec![0u8; 4096 + usize::from(chunks) * 65536];
    v[..8].copy_from_slice(b"ElfFile\0");
    v[16..24].copy_from_slice(&u64::from(chunks.saturating_sub(1)).to_le_bytes());
    v[24..32].copy_from_slice(&1u64.to_le_bytes());
    v[32..36].copy_from_slice(&128u32.to_le_bytes());
    v[36..38].copy_from_slice(&1u16.to_le_bytes());
    v[38..40].copy_from_slice(&3u16.to_le_bytes());
    v[40..42].copy_from_slice(&4096u16.to_le_bytes());
    v[42..44].copy_from_slice(&chunks.to_le_bytes());
    v[120..124].copy_from_slice(&u32::from(dirty).to_le_bytes());
    let crc = crc32fast::hash(&v[..120]);
    v[124..128].copy_from_slice(&crc.to_le_bytes());
    for c in v[4096..].as_chunks_mut::<65536>().0 {
        c[..8].copy_from_slice(b"ElfChnk\0");
        c[40..44].copy_from_slice(&128u32.to_le_bytes());
        c[44..48].copy_from_slice(&512u32.to_le_bytes());
        c[48..52].copy_from_slice(&512u32.to_le_bytes());
        c[128..512].fill(0x11);
        c[512..3000].fill(0x2A);
        let mut h = crc32fast::Hasher::new();
        h.update(&c[..120]);
        h.update(&c[128..512]);
        c[124..128].copy_from_slice(&h.finalize().to_le_bytes());
    }
    v
}

/// Registry hive after the format description (not a real hive): header and `bins` hive bins
/// of 4096 bytes, root key in the first cell.
fn regf_bytes(bins: u32) -> Vec<u8> {
    let mut v = vec![0u8; 4096 * (1 + bins as usize)];
    v[..4].copy_from_slice(b"regf");
    v[4..8].copy_from_slice(&7u32.to_le_bytes());
    v[8..12].copy_from_slice(&7u32.to_le_bytes());
    v[20..24].copy_from_slice(&1u32.to_le_bytes());
    v[24..28].copy_from_slice(&5u32.to_le_bytes());
    v[32..36].copy_from_slice(&1u32.to_le_bytes());
    v[36..40].copy_from_slice(&0x20u32.to_le_bytes());
    v[40..44].copy_from_slice(&(bins * 4096).to_le_bytes());
    v[44..48].copy_from_slice(&1u32.to_le_bytes());
    regf_checksum(&mut v);
    for (i, b) in v[4096..].as_chunks_mut::<4096>().0.iter_mut().enumerate() {
        b[..4].copy_from_slice(b"hbin");
        b[4..8].copy_from_slice(&(i as u32 * 4096).to_le_bytes());
        b[8..12].copy_from_slice(&4096u32.to_le_bytes());
        b[0x20..0x24].copy_from_slice(&(-88i32).to_le_bytes());
        b[0x24..0x26].copy_from_slice(if i == 0 { b"nk" } else { b"vk" });
        b[0x80..0x400].fill(0x6B);
    }
    v
}

fn regf_checksum(v: &mut [u8]) {
    let x = v[..508].as_chunks::<4>().0.iter().fold(0u32, |x, c| {
        x ^ u32::from_le_bytes([c[0], c[1], c[2], c[3]])
    });
    v[508..512].copy_from_slice(&x.to_le_bytes());
}

#[test]
fn complete_files_of_every_type() {
    let files: Vec<(Vec<u8>, &str)> = vec![
        (jpeg_bytes(), "jpg"),
        (png_bytes(), "png"),
        (gif_bytes(), "gif"),
        (bmp_bytes(), "bmp"),
        (wav_bytes(), "wav"),
        (mp4_bytes(b"isom"), "mp4"),
        (mp4_bytes(b"heic"), "heic"),
        (mp4_bytes(b"qt  "), "mov"),
        (tiff_bytes(), "tif"),
        (pdf_bytes(), "pdf"),
        (zip_bytes(&[("a.txt", b"hello")]), "zip"),
        (zip_bytes(&[("[Content_Types].xml", b"<x/>"), ("word/document.xml", b"<w/>")]), "docx"),
        (
            zip_bytes(&[("mimetype", b"application/vnd.oasis.opendocument.text"), ("content.xml", b"<o/>")]),
            "odt",
        ),
        (ole_bytes(), "doc"),
        (b"{\\rtf1\\ansi{\\fonttbl{\\f0 Arial;}}\\f0 hello \\{ world \\} and some more text to pass the minimum}".to_vec(), "rtf"),
        (sqlite_bytes(), "db"),
        (SEVENZ.to_vec(), "7z"),
        (SEVENZ_STORE.to_vec(), "7z"),
        (RAR4.to_vec(), "rar"),
        (RAR4_STORE.to_vec(), "rar"),
        (RAR5.to_vec(), "rar"),
        (MKV.to_vec(), "mkv"),
        (WEBM.to_vec(), "webm"),
        (evtx_bytes(3, false), "evtx"),
        (regf_bytes(3), "hive"),
        (onenote_bytes(), "one"),
        (flown6_onenote::build::toc(&["A.one", "B.one"]), "onetoc2"),
    ];
    let (dev, at) = layout(&files.iter().map(|f| f.0.clone()).collect::<Vec<_>>());
    for fragments in [false, true] {
        let got = run(dev.clone(), fragments, 2);
        let want: Vec<Carved> = files
            .iter()
            .zip(&at)
            .map(|((f, ext), &offset)| Carved {
                offset,
                len: f.len() as u64,
                ext,
                complete: true,
            })
            .collect();
        assert_eq!(got, want, "fragments={fragments}");
    }
}

#[test]
fn broken_files_only_as_fragments() {
    // JPEG: overwritten after two blocks (invalid marker).
    let mut jpg = jpeg_bytes();
    jpg.truncate(2 * B);
    jpg.extend([0xFF, 0x10].repeat(B / 2));
    // PNG: second IDAT chunk damaged.
    let mut png = png_bytes();
    let n = png.len();
    png[n - 100] ^= 0xFF;
    // PDF without %%EOF, ZIP without central directory, MP4 with truncated mdat.
    let mut pdf = pdf_bytes();
    pdf.truncate(3000);
    let mut zip = zip_bytes(&[("a.bin", &[0x5A; 6000])]);
    zip.truncate(5000);
    let mut mp4 = mp4_bytes(b"isom");
    mp4.truncate(3000);
    // JPEG whose rest is zeroed: zeros are valid entropy data, but the fragment still ends
    // at the first empty block.
    let mut wiped = jpeg_bytes();
    wiped.truncate(B + 100);
    wiped.resize(6 * B, 0);
    let (dev, at) = layout(&[jpg, png.clone(), pdf, zip, mp4, wiped]);
    assert_eq!(run(dev.clone(), false, 1), Vec::new());
    let got = run(dev, true, 1);
    assert_eq!(
        brief(&got),
        vec![
            (at[0], "jpg", false),
            (at[1], "png", false),
            (at[2], "pdf", false),
            (at[3], "zip", false),
            (at[4], "mp4", false),
            (at[5], "jpg", false),
        ]
    );
    // JPEG ends at the break point (rounded to the block), the others at the next header
    // or at the empty block – never beyond the neighbouring file.
    assert_eq!(got[0].len, 2 * B as u64);
    assert_eq!(got[5].len, 2 * B as u64);
    for (c, next) in got.iter().zip(at.iter().skip(1)) {
        assert!(c.offset + c.len <= *next, "{c:?}");
    }
    assert!(got[1].len >= B as u64 && got[1].len <= (png.len().div_ceil(B) + 1) as u64 * B as u64);
}

#[test]
fn embedded_files_belong_to_their_container() {
    // A JPEG lies uncompressed in the ZIP and starts there at a block boundary.
    let jpg = jpeg_bytes();
    let find = |z: &[u8]| z.windows(3).position(|w| w == [0xFF, 0xD8, 0xFF]).unwrap();
    let first = find(&zip_bytes(&[("pad.bin", &[]), ("i.jpg", &jpg)]));
    let pad = vec![b'x'; B - first % B];
    let zip = zip_bytes(&[("pad.bin", &pad), ("i.jpg", &jpg)]);
    assert_eq!(find(&zip) % B, 0);
    let (dev, at) = layout(std::slice::from_ref(&zip));
    let got = run(dev, true, 1);
    assert_eq!(
        got,
        vec![Carved {
            offset: at[0],
            len: zip.len() as u64,
            ext: "zip",
            complete: true
        }]
    );
}

#[test]
fn only_free_ranges_and_skip_offsets() {
    let (dev, at) = layout(&[jpeg_bytes(), png_bytes(), gif_bytes()]);
    let len = dev.len() as u64;
    // The PNG lies in allocated space, the GIF was already found via the metadata.
    let free = FreeSpace::new(B as u32, vec![(0, at[1]), (at[2], len - at[2])], len);
    let got = carve(
        &MemDevice(dev),
        &free,
        &CarveOptions::default(),
        &[at[2]],
        None,
        &mut |_, _| {},
    );
    assert_eq!(got.len(), 1);
    assert_eq!((got[0].offset, got[0].ext), (at[0], "jpg"));
}

#[test]
fn result_is_independent_of_threads_and_segments() {
    // Several work packages; one file lies across the package boundary, one embedded in it.
    let total = (SEGMENT as usize) + 4 * (1 << 20);
    let mut dev = vec![0u8; total];
    let big_pdf = {
        let mut v = b"%PDF-1.7\n1 0 obj\n<< >>\nendobj\n".to_vec();
        v.resize(B, b' ');
        v.extend(jpeg_bytes()); // embedded at a block boundary
        v.resize(3 * (1 << 20), b' ');
        let xref = v.len();
        v.extend(format!("xref\n0 1\n0000000000 65535 f \nstartxref\n{xref}\n%%EOF\n").bytes());
        v
    };
    let a = SEGMENT as usize - (1 << 20);
    dev[a..a + big_pdf.len()].copy_from_slice(&big_pdf);
    let p = png_bytes();
    dev[8 * B..8 * B + p.len()].copy_from_slice(&p);
    let one = run(dev.clone(), true, 1);
    let many = run(dev, true, 4);
    assert_eq!(one, many);
    assert_eq!(
        brief(&one),
        vec![(8 * B as u64, "png", true), (a as u64, "pdf", true)]
    );
}

#[test]
fn paths_roundtrip() {
    let c = Carved {
        offset: 123_456_789,
        len: 4242,
        ext: "jpg",
        complete: true,
    };
    let e = c.entry();
    assert_eq!(e.path, "[deleted]/carved/jpg/f00000123456789-4242.jpg");
    assert_eq!(e.deleted.as_deref(), Some(STATE));
    assert_eq!(parse_path(&e.path), Some((123_456_789, 4242)));
    let f = Carved {
        complete: false,
        ..c
    }
    .entry();
    assert_eq!(f.deleted.as_deref(), Some(STATE_FRAGMENT));
    assert_eq!(parse_path(&f.path), Some((123_456_789, 4242)));
    for bad in [
        "[deleted]/mft/jpg/f1-2.jpg",
        "carved/jpg/f1-2.jpg",
        "[deleted]/carved/jpg/x1-2.jpg",
        "[deleted]/carved/jpg/f1-.jpg",
        "[deleted]/carved/jpg/f-1-2.jpg",
    ] {
        assert_eq!(parse_path(bad), None, "{bad}");
    }
}

#[test]
fn garbage_never_panics() {
    // Every header, followed by noise or truncated: no panic, no endless loop.
    let heads: Vec<Vec<u8>> = vec![
        jpeg_bytes(),
        png_bytes(),
        gif_bytes(),
        bmp_bytes(),
        wav_bytes(),
        mp4_bytes(b"isom"),
        tiff_bytes(),
        pdf_bytes(),
        zip_bytes(&[("a", b"b")]),
        ole_bytes(),
        b"{\\rtf1 x".to_vec(),
        sqlite_bytes(),
        SEVENZ.to_vec(),
        RAR4.to_vec(),
        RAR5.to_vec(),
        RAR5_ENC.to_vec(),
        MKV.to_vec(),
        MKV_UNKNOWN.to_vec(),
        evtx_bytes(1, true),
        regf_bytes(2),
        mpf_bytes().0,
        MPF.to_vec(),
        motion_photo_bytes(),
        onenote_bytes(),
    ];
    let mut seed = 0x9E37_79B9u32;
    let mut rnd = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    for h in &heads {
        for cut in [
            16usize,
            20,
            33,
            64,
            200,
            h.len() / 2,
            h.len().saturating_sub(1),
        ] {
            let mut dev = h[..cut.min(h.len())].to_vec();
            dev.extend((0..3 * B).map(|_| rnd() as u8));
            let _ = run(dev, true, 1);
        }
        for _ in 0..40 {
            let mut dev = h.clone();
            let i = rnd() as usize % dev.len().min(600);
            dev[i] = rnd() as u8;
            dev.resize(dev.len().div_ceil(B) * B, 0xFF);
            let _ = run(dev, true, 1);
        }
    }
}

/// A OneNote section with an attachment (an embedded PNG inside belongs to the section).
fn onenote_bytes() -> Vec<u8> {
    flown6_onenote::build::section(&[flown6_onenote::build::PageSpec {
        title: "Carving".into(),
        paragraphs: vec!["Text auf der Seite".into()],
        time: 1_796_652_522,
        attachment: Some(("bild.png".into(), png_bytes(), ".png".into())),
        ..Default::default()
    }])
}

#[test]
fn onenote_header_root_list_and_length() {
    let one = onenote_bytes();
    // Root list footer damaged: only a fragment of the header.
    let root = u64::from_le_bytes(one[172..180].try_into().unwrap()) as usize;
    let cb = u32::from_le_bytes(one[180..184].try_into().unwrap()) as usize;
    let broken = flip(one.clone(), root + cb - 3);
    // Truncated: the header names more than is there.
    let mut cut = one.clone();
    cut.truncate(one.len() - 200);
    // Unknown file format GUID: not OneNote at all.
    let foreign = flip(one.clone(), 50);
    let (dev, at) = layout(&[one.clone(), broken, foreign]);
    let got = run(dev.clone(), false, 1);
    assert_eq!(brief(&got), vec![(at[0], "one", true)]);
    assert_eq!(got[0].len, one.len() as u64);
    let got = run(dev, true, 1);
    assert_eq!(
        brief(&got),
        vec![(at[0], "one", true), (at[1], "one", false)]
    );
    // At the end of the device the truncated section is a fragment.
    let got = run(cut.clone(), true, 1);
    assert_eq!(brief(&got), vec![(0, "one", false)]);
    assert_eq!(run(cut, false, 1), Vec::new());
}

/// Changes one byte.
fn flip(mut v: Vec<u8>, at: usize) -> Vec<u8> {
    v[at] ^= 0x55;
    v
}

#[test]
fn broken_new_formats_only_as_fragments() {
    // Header valid, but the end does not follow from the structure: only with the extra option.
    let mut evtx = evtx_bytes(3, false);
    evtx[4096 + 2 * 65536 + 60] ^= 1; // header of the third chunk
    let mut regf = regf_bytes(3);
    regf[3 * 4096 + 4] ^= 1; // offset in the third hive bin
    let mut cut_mkv = MKV.to_vec();
    cut_mkv.truncate(5000);
    let fragments: Vec<Vec<u8>> = vec![
        flip(SEVENZ.to_vec(), SEVENZ.len() - 5), // next header damaged
        flip(RAR4_STORE.to_vec(), RAR4_STORE.len() - 3), // end-of-archive block
        flip(RAR5.to_vec(), RAR5.len() - 3),
        RAR4_ENC.to_vec(), // encrypted headers: chain not checkable
        RAR5_ENC.to_vec(),
        MKV_UNKNOWN.to_vec(), // segment of unknown size
        cut_mkv,
        evtx,
        regf,
    ];
    // Even the header fails the checksum (or the first block is missing): nothing at all.
    let mut evtx0 = evtx_bytes(2, false);
    evtx0[4096 + 9] ^= 1;
    let mut regf0 = regf_bytes(2);
    regf0[4096] = b'x';
    let nothing: Vec<Vec<u8>> = vec![
        flip(SEVENZ.to_vec(), 13),      // start header
        flip(RAR4.to_vec(), 9),         // main header
        flip(RAR5.to_vec(), 14),        // main header
        flip(RAR4.to_vec(), 25),        // first file header
        flip(MKV.to_vec(), 0x1B),       // DocType
        flip(evtx_bytes(2, false), 50), // file header
        flip(regf_bytes(2), 100),       // header checksum
        evtx0,
        regf0,
    ];
    let n = fragments.len();
    let all: Vec<Vec<u8>> = fragments.into_iter().chain(nothing).collect();
    let (dev, at) = layout(&all);
    assert_eq!(run(dev.clone(), false, 1), Vec::new());
    let got = run(dev, true, 2);
    let want: Vec<(u64, &str, bool)> = [
        "7z", "rar", "rar", "rar", "rar", "mkv", "mkv", "evtx", "hive",
    ]
    .iter()
    .zip(&at)
    .map(|(ext, &at)| (at, *ext, false))
    .collect();
    assert_eq!(want.len(), n);
    assert_eq!(brief(&got), want);
    // Fragments end at the break point: two valid chunks or hive bins.
    assert_eq!(got[7].len, 4096 + 2 * 65536);
    assert_eq!(got[8].len, 3 * 4096);
    for (c, next) in got.iter().zip(at.iter().skip(1)) {
        assert!(c.offset + c.len <= *next, "{c:?}");
    }
}

#[test]
fn evtx_dirty_header_counts_following_chunks() {
    // Not closed cleanly: the header names 1 chunk, 3 valid ones follow.
    let mut v = evtx_bytes(3, true);
    v[42..44].copy_from_slice(&1u16.to_le_bytes());
    let crc = crc32fast::hash(&v[..120]);
    v[124..128].copy_from_slice(&crc.to_le_bytes());
    let (dev, at) = layout(std::slice::from_ref(&v));
    let got = run(dev, false, 1);
    assert_eq!(got.len(), 1);
    assert_eq!((got[0].offset, got[0].len), (at[0], v.len() as u64));
}

#[test]
fn small_images_are_filtered() {
    let tiff_small = tiff_bytes(); // 4 × 4
    let mut webp = b"RIFF".to_vec();
    webp.extend(22u32.to_le_bytes());
    webp.extend(b"WEBPVP8X");
    webp.extend(10u32.to_le_bytes());
    webp.extend([0, 0, 0, 0, 15, 0, 0, 15, 0, 0]); // 16 × 16
    webp.resize(100, 0); // past the end, only so that the find has the minimum length
    webp[4..8].copy_from_slice(&92u32.to_le_bytes());
    webp[16..20].copy_from_slice(&80u32.to_le_bytes());
    let mut heic = bx(b"ftyp", b"heic\0\0\0\0heic");
    heic.extend(heic_meta(32, 32));
    heic.extend(bx(b"mdat", &[7; 300]));
    let files = vec![
        jpeg_with(16, 16, &[]),
        jpeg_with(64, 64, &[]),
        png_with(63, 64, &[0x78, 0x9C]),
        png_with(640, 480, &[0x78, 0x9C]),
        gif_with(1, 1),
        gif_with(200, 100),
        bmp_bytes(), // 2 × 2
        tiff_small,
        webp,
        heic,
        mp4_bytes(b"heic"), // 640 × 480
        pdf_bytes(),        // not an image: stays
    ];
    let (dev, at) = layout(&files);
    let all = CarveOptions {
        min_pixels: None,
        ..Default::default()
    };
    assert_eq!(run_opts(dev.clone(), &all).0.len(), files.len());
    let zero = CarveOptions {
        min_pixels: Some(0),
        ..Default::default()
    };
    assert_eq!(run_opts(dev.clone(), &zero), run_opts(dev.clone(), &all));
    // Default: below 64 × 64 pixels is dropped.
    let (got, small) = run_opts(dev.clone(), &CarveOptions::default());
    assert_eq!(
        brief(&got),
        vec![
            (at[1], "jpg", true),
            (at[3], "png", true),
            (at[5], "gif", true),
            (at[10], "heic", true),
            (at[11], "pdf", true),
        ]
    );
    assert_eq!(small, 7);
    // The summary counts the discarded ones of this thread's last call.
    let len = dev.len() as u64;
    let free = FreeSpace::new(B as u32, vec![(0, len)], len);
    let mut sum = CarveSummary::default();
    for _ in 0..2 {
        let opts = CarveOptions::default();
        let (found, small) = carve_counted(
            &MemDevice(dev.clone()),
            &free,
            &opts,
            &[],
            None,
            &mut |_, _| {},
        );
        sum.add(&found, len, small);
    }
    assert_eq!((sum.files, sum.filtered_small), (10, 14));
    // Old settings and reports without the new fields stay readable.
    let o: CarveOptions = serde_json::from_str(r#"{"fragments":true}"#).unwrap();
    assert_eq!((o.fragments, o.min_pixels), (true, Some(MIN_PIXELS)));
    let s: CarveSummary = serde_json::from_str(
        r#"{"fragments":false,"scanned_bytes":1,"files":0,"fragment_files":0,"by_type":{}}"#,
    )
    .unwrap();
    assert_eq!(s.filtered_small, 0);
}

#[test]
fn complete_needs_what_a_decoder_needs() {
    let find = |v: &[u8], pat: &[u8]| v.windows(pat.len()).position(|w| w == pat).unwrap();
    // JPEG: the scan refers to an AC table that does not exist.
    let mut jpg_no_table = jpeg_bytes();
    let dht = find(&jpg_no_table, &[0xFF, 0xC4, 0, 20, 0x10]);
    jpg_no_table[dht + 4] = 0x11;
    // JPEG: quantization table missing (segment turned into a comment).
    let mut jpg_no_dqt = jpeg_bytes();
    let dqt = find(&jpg_no_dqt, &[0xFF, 0xDB]);
    jpg_no_dqt[dqt + 1] = 0xFE;
    // JPEG: scan names a component the frame does not have; width 0.
    let mut jpg_comp = jpeg_bytes();
    let sos = find(&jpg_comp, &[0xFF, 0xDA, 0, 8, 1]);
    jpg_comp[sos + 5] = 9;
    let jpg_zero = jpeg_with(0, 80, &[]);
    // PNG: no zlib header, invalid colour type, no IDAT.
    let png_zlib = png_with(100, 80, &[0x12, 0x34]);
    let mut png_ihdr = png_bytes();
    png_ihdr[25] = 5;
    let crc = crc32fast::hash(&png_ihdr[12..29]);
    png_ihdr[29..33].copy_from_slice(&crc.to_be_bytes());
    let mut png_no_idat = png_bytes();
    while let Some(i) = png_no_idat.windows(4).position(|w| w == b"IDAT") {
        png_no_idat[i..i + 4].copy_from_slice(b"teXt");
        let len = u32::from_be_bytes(png_no_idat[i - 4..i].try_into().unwrap()) as usize;
        let crc = crc32fast::hash(&png_no_idat[i..i + 4 + len]);
        png_no_idat[i + 4 + len..i + 8 + len].copy_from_slice(&crc.to_be_bytes());
    }
    // MP4: `moov` without `mvhd`; empty `mdat`.
    let ftyp = bx(b"ftyp", b"isom\0\0\x02\0isom");
    let mut mp4_no_mvhd = ftyp.clone();
    mp4_no_mvhd.extend(bx(b"mdat", &[7; 500]));
    mp4_no_mvhd.extend(bx(b"moov", &bx(b"trak", &[0; 100])));
    let mut mp4_empty = ftyp.clone();
    mp4_empty.extend(bx(b"mdat", &[]));
    let mut moov = bx(b"mvhd", &[0; 100]);
    moov.extend(bx(b"trak", &[0; 80]));
    mp4_empty.extend(bx(b"moov", &moov));
    // HEIC: `meta` without content.
    let mut heic = bx(b"ftyp", b"heic\0\0\0\0heic");
    heic.extend(bx(b"meta", &[0; 100]));
    heic.extend(bx(b"mdat", &[7; 300]));
    // PDF: no object; unknown version.
    let mut pdf_no_obj = pdf_bytes();
    let o = find(&pdf_no_obj, b" obj");
    pdf_no_obj[o..o + 4].copy_from_slice(b" xxx");
    let mut pdf_version = pdf_bytes();
    pdf_version[5] = b'7';
    let files = vec![
        jpg_no_table,
        jpg_no_dqt,
        jpg_comp,
        jpg_zero,
        png_zlib,
        png_ihdr,
        png_no_idat,
        mp4_no_mvhd,
        mp4_empty,
        heic,
        pdf_no_obj,
        pdf_version,
    ];
    let (dev, _) = layout(&files);
    assert_eq!(run(dev, false, 1), Vec::new());
}

/// Main image with an MPF index (APP2) and a follow-up image directly after it: (file, length of the
/// main image).
fn mpf_bytes() -> (Vec<u8>, usize) {
    let second = jpeg_with(40, 30, &[]);
    let app2 = |main_len: u32| {
        let mut m = b"MPF\0II*\0".to_vec();
        m.extend(8u32.to_le_bytes());
        m.extend(3u16.to_le_bytes());
        let mut entry = |tag: u16, ty: u16, n: u32, val: [u8; 4]| {
            m.extend(tag.to_le_bytes());
            m.extend(ty.to_le_bytes());
            m.extend(n.to_le_bytes());
            m.extend(val);
        };
        entry(0xB000, 7, 4, *b"0100");
        entry(0xB001, 4, 1, 2u32.to_le_bytes());
        entry(0xB002, 7, 32, 50u32.to_le_bytes());
        m.extend(0u32.to_le_bytes());
        // Offsets count from the TIFF header in the MPF segment (file offset 10).
        for (size, off) in [
            (main_len, 0),
            (second.len() as u32, main_len.saturating_sub(10)),
        ] {
            m.extend(0x0003_0000u32.to_le_bytes());
            m.extend(size.to_le_bytes());
            m.extend(off.to_le_bytes());
            m.extend([0; 4]);
        }
        let mut seg = vec![0xFF, 0xE2];
        seg.extend((m.len() as u16 + 2).to_be_bytes());
        seg.extend(m);
        seg
    };
    let main_len = jpeg_with(100, 80, &app2(0)).len();
    let mut v = jpeg_with(100, 80, &app2(main_len as u32));
    assert_eq!(v.len(), main_len);
    v.extend(&second);
    (v, main_len)
}

/// JPEG whose XMP names a motion photo, with an appended MP4.
fn motion_photo_bytes() -> Vec<u8> {
    let mut xmp = b"http://ns.adobe.com/xap/1.0/\0".to_vec();
    xmp.extend(b"<x:xmpmeta><rdf:Description GCamera:MotionPhoto=\"1\"/></x:xmpmeta>");
    let mut seg = vec![0xFF, 0xE1];
    seg.extend((xmp.len() as u16 + 2).to_be_bytes());
    seg.extend(xmp);
    let mut v = jpeg_with(100, 80, &seg);
    v.extend(mp4_bytes(b"isom"));
    v
}

#[test]
fn jpeg_with_trailer_is_carved_whole() {
    let (mpf, main_len) = mpf_bytes();
    // Follow-up image damaged: only the main image remains.
    let mut mpf_broken = mpf.clone();
    mpf_broken[main_len + 3] = 0x00;
    // Follow-up image not directly after it (offset points into nothing).
    let mut mpf_gap = mpf.clone();
    mpf_gap.truncate(main_len);
    let motion = motion_photo_bytes();
    let plain_len = jpeg_bytes().len();
    // MP4 after a JPEG without a hint in the XMP: does not belong to it.
    let mut unrelated = jpeg_bytes();
    unrelated.extend(mp4_bytes(b"isom"));
    // Motion photo with a damaged video (`moov` missing).
    let mut motion_broken = motion.clone();
    let m = motion_broken
        .windows(4)
        .rposition(|w| w == b"moov")
        .unwrap();
    motion_broken[m..m + 4].copy_from_slice(b"xxxx");
    // Marker `MotionPhoto_Data` before the video, without XMP.
    let mut marked = jpeg_bytes();
    marked.extend([0, 0, 0x30, 0x0A, 16, 0, 0, 0]);
    marked.extend(b"MotionPhoto_Data");
    marked.extend(mp4_bytes(b"isom"));
    let motion_main = motion.len() - mp4_bytes(b"isom").len();
    let files = vec![
        mpf.clone(),
        mpf_broken,
        mpf_gap,
        motion.clone(),
        unrelated,
        motion_broken,
        marked.clone(),
        MPF.to_vec(),
    ];
    let (dev, at) = layout(&files);
    let got = run(dev, false, 1);
    let lens: Vec<(u64, u64, &str)> = got.iter().map(|c| (c.offset, c.len, c.ext)).collect();
    assert_eq!(
        lens,
        vec![
            (at[0], mpf.len() as u64, "jpg"),
            (at[1], main_len as u64, "jpg"),
            (at[2], main_len as u64, "jpg"),
            (at[3], motion.len() as u64, "jpg"),
            (at[4], plain_len as u64, "jpg"),
            (at[5], motion_main as u64, "jpg"),
            (at[6], marked.len() as u64, "jpg"),
            (at[7], MPF.len() as u64, "jpg"),
        ]
    );
}

/// Check against real files outside the repo: every file in the directory
/// `FLOWN6_CARVE_SAMPLES` must be found as one complete file.
#[test]
#[ignore = "needs FLOWN6_CARVE_SAMPLES"]
fn real_samples() {
    let dir = std::env::var("FLOWN6_CARVE_SAMPLES").unwrap();
    let mut bad = 0;
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        let data = std::fs::read(&p).unwrap();
        let size = data.len() as u64;
        let (dev, at) = layout(&[data]);
        let got = run(dev, true, 1);
        let first = got.first().filter(|c| c.offset == at[0]);
        println!("{}: {size} bytes -> {first:?}", p.display());
        bad += usize::from(!first.is_some_and(|c| c.complete && c.len <= size));
    }
    assert_eq!(bad, 0);
}

/// Rough throughput measurement (not part of the normal tests):
/// `cargo test --release -p flown6-image --lib carve::tests::throughput -- --ignored --nocapture`.
/// 1 GiB of random data and 1 GiB of zeros in memory, unit 512 bytes.
#[test]
#[ignore = "measurement, takes long and needs 2 GiB of memory"]
fn throughput() {
    let half = 1usize << 30;
    let mut dev = vec![0u8; 2 * half];
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    for c in dev[..half].as_chunks_mut::<8>().0 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        c.copy_from_slice(&x.to_le_bytes());
    }
    let len = dev.len() as u64;
    let dev = MemDevice(dev);
    for (block, threads) in [(512u32, 1usize), (4096, 1), (512, 0)] {
        let free = FreeSpace::new(block, vec![(0, len)], len);
        let opts = CarveOptions {
            fragments: true,
            threads,
            ..Default::default()
        };
        let t = std::time::Instant::now();
        let found = carve(&dev, &free, &opts, &[], None, &mut |_, _| {});
        let s = t.elapsed().as_secs_f64();
        println!(
            "unit {block}, threads {threads}: {:.0} MiB/s ({} finds, {s:.2} s)",
            (len >> 20) as f64 / s,
            found.len()
        );
    }
}

/// Headers of virtual disks (ADR 0038): a contiguous VDI is returned whole, a
/// truncated one only reported (fragment only in fragment mode).
#[test]
fn vm_disk_headers() {
    use std::io::Read;
    let mut vdi = Vec::new();
    flate2::read::GzDecoder::new(
        std::fs::File::open(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/data/vm/vdi_dynamic.vdi.gz"),
        )
        .unwrap(),
    )
    .read_to_end(&mut vdi)
    .unwrap();
    let data_off = u64::from(u32::from_le_bytes(vdi[0x158..0x15C].try_into().unwrap()));
    let whole = |v: &[u8]| {
        let mut dev = vec![0u8; 3 * B];
        dev.extend_from_slice(v);
        dev.resize(dev.len().div_ceil(B) * B + B, 0);
        dev
    };
    let carve = |dev: Vec<u8>, fragments: bool| {
        let len = dev.len() as u64;
        let free = FreeSpace::new(B as u32, vec![(0, len)], len);
        let opts = CarveOptions {
            fragments,
            threads: 1,
            min_pixels: None,
        };
        carve_full(&MemDevice(dev), &free, &opts, &[], None, &mut |_, _| {})
    };
    let r = carve(whole(&vdi), false);
    assert_eq!(brief(&r.found), vec![(3 * B as u64, "vdi", true)]);
    assert_eq!(r.found[0].len, vdi.len() as u64);
    assert_eq!(r.disks.len(), 1);
    assert!(r.disks[0].complete);
    assert_eq!(r.disks[0].format, "vdi");
    assert_eq!(r.disks[0].disk_size, 3200 * 512);
    // Truncated (rest overwritten): only the header is reported.
    let cut = &vdi[..data_off as usize + 8192];
    let mut dev = whole(cut);
    let end = 3 * B + cut.len();
    dev[end..end + 16].copy_from_slice(b"\xFF\xD8\xFF\xE0zzzzzzzzzzzz");
    let r = carve(dev.clone(), false);
    assert!(r.found.is_empty());
    assert_eq!(r.disks.len(), 1);
    assert!(!r.disks[0].complete);
    assert_eq!(r.disks[0].file_size, Some(vdi.len() as u64));
    let r = carve(dev, true);
    assert_eq!(brief(&r.found)[0], (3 * B as u64, "vdi", false));
    assert_eq!(r.found[0].len, data_off);
}

/// End markers across a piece boundary of the shared marks index (1 MiB): the ZIP's
/// end-of-central-directory and its fields, and the PDF's `%%EOF`, straddle it.
#[test]
fn end_markers_across_index_pieces() {
    let piece = marks::PIECE as usize;
    // The free range starts at the file (units count from the range start).
    let run_at = |dev: Vec<u8>, at: usize| {
        let len = dev.len() as u64;
        let free = FreeSpace::new(B as u32, vec![(at as u64, len - at as u64)], len);
        let opts = CarveOptions {
            min_pixels: None,
            ..Default::default()
        };
        carve(&MemDevice(dev), &free, &opts, &[], None, &mut |_, _| {})
    };
    for split in [1usize, 2, 3, 4, 5, 10, 15, 21] {
        // ZIP: the EOCD signature starts `split` bytes before the boundary.
        let z = zip_bytes(&[("a.txt", &vec![b'x'; 3000])]);
        let at = piece - split - (z.len() - 22);
        let mut dev = vec![0u8; 2 * piece];
        dev[at..at + z.len()].copy_from_slice(&z);
        let got = run_at(dev, at);
        assert_eq!(
            brief(&got),
            vec![(at as u64, "zip", true)],
            "zip, split {split}"
        );
        assert_eq!(got[0].len, z.len() as u64);
        // PDF: `%%EOF` starts `split` bytes before the boundary.
        let p = pdf_bytes();
        let at = piece - split - (p.len() - 6);
        let mut dev = vec![0u8; 2 * piece];
        dev[at..at + p.len()].copy_from_slice(&p);
        let got = run_at(dev, at);
        assert_eq!(
            brief(&got),
            vec![(at as u64, "pdf", true)],
            "pdf, split {split}"
        );
        assert_eq!(got[0].len, p.len() as u64);
    }
}

/// Device that counts the bytes read.
struct Counting(MemDevice, std::sync::atomic::AtomicU64);

impl BlockDevice for Counting {
    fn size(&self) -> u64 {
        self.0.size()
    }
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.0.read_at(offset, buf)?;
        self.1.fetch_add(n as u64, Ordering::Relaxed);
        Ok(n)
    }
}

/// Fragmented ZIPs and PDFs (header without an end) are searched far ahead for their end; the
/// marks are read once for all headers and threads, not again per header (that read the
/// unallocated space many times over).
#[test]
fn fragments_without_end_do_not_reread_the_device() {
    let total = 2 * SEGMENT as usize;
    let mut dev = vec![0u8; total];
    let z = zip_bytes(&[("a.txt", &vec![b'x'; 3000])]);
    let p = pdf_bytes();
    // A header (truncated before its end) every MiB.
    for (k, at) in (0..total).step_by(1 << 20).enumerate() {
        let f = if k % 2 == 0 { &z[..1000] } else { &p[..1000] };
        dev[at..at + f.len()].copy_from_slice(f);
    }
    let len = dev.len() as u64;
    for threads in [1, 4] {
        let d = Counting(MemDevice(dev.clone()), std::sync::atomic::AtomicU64::new(0));
        let free = FreeSpace::new(B as u32, vec![(0, len)], len);
        let opts = CarveOptions {
            fragments: true,
            threads,
            min_pixels: None,
        };
        let found = carve(&d, &free, &opts, &[], None, &mut |_, _| {});
        assert_eq!(found.len(), total >> 20, "threads {threads}");
        assert!(found.iter().all(|c| !c.complete));
        let read = d.1.load(Ordering::Relaxed);
        assert!(
            read < 4 * len,
            "threads {threads}: {read} bytes read for {len}"
        );
    }
}

/// A complete file A crosses a package boundary; in it, at the first unit of the next
/// package, lies the header of B (a BMP whose length from the header reaches beyond A's
/// end); behind A's end, inside B's extent, lies C. The sequential scan skips B (inside A) and
/// finds C. A package that starts at B used to measure B, skip C, and only later drop B as part
/// of A – so C depended on the package size. The finds must be the same for every package size
/// and thread count.
#[test]
fn files_behind_a_container_do_not_depend_on_package_boundaries() {
    let seg = 64 * B;
    let a = seg - 3 * B;
    // A: PDF of six units; the BMP header of B at its relative offset 3 * B (= `seg`).
    let mut pdf = b"%PDF-1.4\n1 0 obj\n<< /Type /Catalog >>\nendobj\n".to_vec();
    pdf.resize(3 * B, b' ');
    let (w, h) = (64u32, 200u32);
    let pixels = w * 3 * h;
    let mut bmp = b"BM".to_vec();
    bmp.extend((54 + pixels).to_le_bytes());
    bmp.extend([0; 4]);
    bmp.extend(54u32.to_le_bytes());
    bmp.extend(40u32.to_le_bytes());
    bmp.extend(w.to_le_bytes());
    bmp.extend(h.to_le_bytes());
    bmp.extend(1u16.to_le_bytes());
    bmp.extend(24u16.to_le_bytes());
    bmp.extend([0; 24]);
    pdf.extend(&bmp);
    pdf.resize(6 * B - 200, b' ');
    let xref = pdf.len();
    pdf.extend(b"xref\n0 2\n0000000000 65535 f \n0000000009 00000 n \ntrailer\n<< /Size 2 >>\n");
    pdf.extend(format!("startxref\n{xref}\n%%EOF\n").bytes());
    let c = (a + pdf.len()).div_ceil(B) * B;
    let png = png_bytes();
    assert!(
        c + png.len() < seg + 54 + pixels as usize,
        "C lies inside B"
    );
    let mut dev = vec![0u8; 4 * seg];
    dev[a..a + pdf.len()].copy_from_slice(&pdf);
    dev[c..c + png.len()].copy_from_slice(&png);
    let len = dev.len() as u64;
    let dev = MemDevice(dev);
    let free = FreeSpace::new(B as u32, vec![(0, len)], len);
    let mut results = Vec::new();
    for package in [
        seg as u64,
        2 * B as u64,
        5 * B as u64,
        3 * seg as u64,
        u64::MAX >> 1,
    ] {
        for threads in [1, 4] {
            let opts = CarveOptions {
                fragments: false,
                threads,
                min_pixels: None,
            };
            let run = carve_packages(&dev, &free, &opts, &[], None, &mut |_, _| {}, package);
            results.push((package, threads, run.found));
        }
    }
    let want = vec![(a as u64, "pdf", true), (c as u64, "png", true)];
    for (package, threads, found) in &results {
        assert_eq!(brief(found), want, "package {package}, threads {threads}");
        assert_eq!(found, &results[0].2);
    }
}
