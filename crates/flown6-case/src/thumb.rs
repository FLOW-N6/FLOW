//! Thumbnails: JPEG ≤ 32 KB, deterministic (same input → same bytes).

use image::ImageReader;
use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use std::io::Cursor;

pub const MAX_THUMB_BYTES: usize = 32 * 1024;
const EDGES: [u32; 4] = [256, 192, 128, 96];
const QUALITIES: [u8; 3] = [80, 65, 50];
/// Larger inputs are not decoded (protection against decompression bombs).
pub const MAX_INPUT_BYTES: usize = 64 * 1024 * 1024;
const MAX_PIXELS: u64 = 80_000_000;

/// MIME type from the magic bytes, from the shared format table [`crate::magic`]
/// (also weak signatures such as MP3 frame sync and `BM`).
pub fn sniff_mime(data: &[u8]) -> Option<&'static str> {
    crate::magic::identify(data).map(|f| f.mime)
}

/// Thumbnail and perceptual hash (PDQ, ADR 0019) of a file, from one decoding pass.
#[derive(Debug, Default, Clone)]
pub struct Preview {
    pub thumb: Option<Vec<u8>>,
    pub perceptual: Option<crate::pdq::Perceptual>,
    /// Filmstrip of a video (schema 9); empty for everything else.
    pub frames: Vec<VideoFrame>,
}

/// Still of a video for the filmstrip: position (ms from start) and JPEG.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoFrame {
    pub t_ms: i64,
    pub jpeg: Vec<u8>,
}

/// This many stills make up the filmstrip of a video.
pub const FILMSTRIP_FRAMES: usize = 10;

/// Positions (seconds) of the stills: [`FILMSTRIP_FRAMES`] evenly spaced between a margin
/// of 8 % of the duration (at most 3 s) at the start and at the end; for very short videos without margin.
pub fn filmstrip_times(duration: f64) -> Vec<f64> {
    if !duration.is_finite() || duration <= 0.0 {
        return vec![];
    }
    if duration <= 0.1 {
        return vec![0.0; FILMSTRIP_FRAMES];
    }
    let mut pad = (duration * 0.08).clamp(0.0, 3.0);
    if duration - 2.0 * pad <= 0.1 {
        pad = 0.0;
    }
    let usable = (duration - 2.0 * pad).max(0.0);
    let last = (duration - 0.05).max(0.0);
    (0..FILMSTRIP_FRAMES)
        .map(|i| (pad + usable * i as f64 / (FILMSTRIP_FRAMES - 1) as f64).clamp(0.0, last))
        .collect()
}

/// Thumbnail for arbitrary data: the image itself or – if it cannot be decoded – an
/// embedded preview image (EXIF for JPEG/TIFF/RAW, Office/OpenDocument). HEIC and videos
/// need an external decoder and are not handled here.
pub fn thumb_for(data: &[u8]) -> Option<Vec<u8>> {
    preview_for(data).thumb
}

/// Like [`thumb_for`], plus the perceptual hash of the image itself (never from an embedded
/// preview image: that would be a different, smaller image).
pub fn preview_for(data: &[u8]) -> Preview {
    if let Some(p) = make_preview(data) {
        return p;
    }
    let thumb = exif_thumbnail(data).and_then(make_thumb).or_else(|| {
        data.starts_with(b"PK\x03\x04")
            .then(|| office_thumbnail(data).and_then(|d| make_thumb(&d)))
            .flatten()
    });
    Preview {
        thumb,
        perceptual: None,
        frames: vec![],
    }
}

/// Decodes image data (with limits against decompression bombs); `None` if not an image.
fn decode(data: &[u8]) -> Option<image::DynamicImage> {
    let is_ico = data.starts_with(&[0, 0, 1, 0]) && data.len() > 22;
    if data.len() > MAX_INPUT_BYTES
        || !(is_ico
            || sniff_mime(data).is_some_and(|m| m.starts_with("image/") && m != "image/heic"))
    {
        return None;
    }
    let reader = ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .ok()?;
    let (w, h) = reader.into_dimensions().ok()?;
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > MAX_PIXELS {
        return None;
    }
    ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .ok()?
        .decode()
        .ok()
}

/// Thumbnail and perceptual hash if the data is a decodable image.
pub fn make_preview(data: &[u8]) -> Option<Preview> {
    let img = decode(data)?;
    // One downscale of the full image for both: PDQ hashes the ≤ 512 px copy anyway (same
    // hash as from the full image), and the thumbnail (≤ 256 px) is made from it instead of
    // resizing the full image a second time.
    let small = crate::pdq::downscaled(&img);
    Some(Preview {
        thumb: thumb_from_image(&small),
        perceptual: crate::pdq::from_image(&small),
        frames: vec![],
    })
}

/// Creates a thumbnail if the data is a decodable image.
pub fn make_thumb(data: &[u8]) -> Option<Vec<u8>> {
    thumb_from_image(&decode(data)?)
}

/// Thumbnail from raw RGB pixels (3 bytes per pixel, row by row), e.g. the rendered first
/// page of a document. `None` if dimensions and length do not match.
pub fn thumb_from_rgb(width: u32, height: u32, rgb: Vec<u8>) -> Option<Vec<u8>> {
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > MAX_PIXELS {
        return None;
    }
    let img = image::RgbImage::from_raw(width, height, rgb)?;
    thumb_from_image(&image::DynamicImage::ImageRgb8(img))
}

fn thumb_from_image(img: &image::DynamicImage) -> Option<Vec<u8>> {
    for edge in EDGES {
        let small = if img.width() > edge || img.height() > edge {
            img.resize(edge, edge, FilterType::Triangle)
        } else {
            img.clone()
        };
        let rgb = small.to_rgb8();
        for q in QUALITIES {
            let mut out = Vec::new();
            let enc = JpegEncoder::new_with_quality(&mut out, q);
            if rgb.write_with_encoder(enc).is_err() {
                return None;
            }
            if out.len() <= MAX_THUMB_BYTES {
                return Some(out);
            }
        }
    }
    None
}

/// Embedded JPEG preview image from EXIF (IFD1, tags 0x0201/0x0202): JPEG (APP1) and
/// TIFF-based formats (also many camera RAWs).
pub fn exif_thumbnail(data: &[u8]) -> Option<&[u8]> {
    let tiff = if data.starts_with(b"\xFF\xD8") {
        let mut p = 2usize;
        loop {
            if data.get(p)? != &0xFF {
                return None;
            }
            let marker = *data.get(p + 1)?;
            let len = usize::from(u16::from_be_bytes([*data.get(p + 2)?, *data.get(p + 3)?]));
            if marker == 0xE1 && data.get(p + 4..p + 10)? == b"Exif\0\0" {
                break data.get(p + 10..p + 2 + len)?;
            }
            if marker == 0xDA || len < 2 {
                return None;
            }
            p += 2 + len;
        }
    } else if data.starts_with(b"II*\0") || data.starts_with(b"MM\0*") {
        data
    } else {
        return None;
    };
    let le = tiff.starts_with(b"II");
    let u16_at = |o: usize| -> Option<usize> {
        let b = [*tiff.get(o)?, *tiff.get(o + 1)?];
        Some(usize::from(if le {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        }))
    };
    let u32_at = |o: usize| -> Option<usize> {
        let b: [u8; 4] = tiff.get(o..o + 4)?.try_into().ok()?;
        Some(
            (if le {
                u32::from_le_bytes(b)
            } else {
                u32::from_be_bytes(b)
            }) as usize,
        )
    };
    let ifd0 = u32_at(4)?;
    let n0 = u16_at(ifd0)?;
    let ifd1 = u32_at(ifd0 + 2 + n0 * 12)?;
    if ifd1 == 0 {
        return None;
    }
    let (mut off, mut len) = (None, None);
    for i in 0..u16_at(ifd1)?.min(256) {
        let e = ifd1 + 2 + i * 12;
        match u16_at(e)? {
            0x0201 => off = u32_at(e + 8),
            0x0202 => len = u32_at(e + 8),
            _ => {}
        }
    }
    let thumb = tiff.get(off?..off?.checked_add(len?)?)?;
    thumb.starts_with(b"\xFF\xD8").then_some(thumb)
}

/// Preview image that Office (`docProps/thumbnail.*`), OpenDocument (`Thumbnails/thumbnail.png`) or
/// iWork (`preview.jpg`, `QuickLook/Thumbnail.*`) writes into the ZIP file. At most 8 MiB unpacked.
pub fn office_thumbnail(data: &[u8]) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut zip = zip::ZipArchive::new(Cursor::new(data)).ok()?;
    let i = (0..zip.len()).find(|&i| {
        zip.name_for_index(i).and_then(|n| n.ok()).is_some_and(|n| {
            matches!(
                n.to_ascii_lowercase().as_str(),
                "docprops/thumbnail.jpeg"
                    | "docprops/thumbnail.jpg"
                    | "docprops/thumbnail.png"
                    | "thumbnails/thumbnail.png"
                    | "preview.jpg"
                    | "preview-web.jpg"
                    | "quicklook/thumbnail.jpg"
                    | "quicklook/thumbnail.png"
            )
        })
    })?;
    let f = zip.by_index(i).ok()?;
    let mut out = Vec::new();
    f.take(8 << 20).read_to_end(&mut out).ok()?;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// MPEG-1 Layer III, 128 kbit/s, 44.1 kHz: 417 bytes per frame.
    fn mp3_frames(n: usize) -> Vec<u8> {
        let mut v = vec![];
        for _ in 0..n {
            let mut f = vec![0u8; 417];
            f[..4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x44]);
            v.extend(f);
        }
        v
    }

    #[test]
    fn filmstrip_times_follow_the_rule() {
        let t = filmstrip_times(100.0);
        assert_eq!(t.len(), FILMSTRIP_FRAMES);
        // 8 % would be 8 s, at most 3 s margin.
        assert!((t[0] - 3.0).abs() < 1e-9 && (t[9] - 97.0).abs() < 1e-9);
        let short = filmstrip_times(0.15);
        assert!(short.iter().all(|x| *x >= 0.0 && *x <= 0.1));
        assert_eq!(filmstrip_times(0.05), vec![0.0; FILMSTRIP_FRAMES]);
        assert!(filmstrip_times(0.0).is_empty() && filmstrip_times(f64::NAN).is_empty());
    }

    #[test]
    fn utf16_text_is_not_mp3() {
        // Windows text files (.inf, .ini, .ps1 …) in UTF-16LE with BOM.
        let text: Vec<u8> = "\u{feff}[Version]\r\nSignature=\"$Windows NT$\"\r\n"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(&text[..2], &[0xFF, 0xFE]);
        assert_eq!(sniff_mime(&text), None);
        assert_eq!(sniff_mime(&[0xFF, 0xFF, 0xFF, 0xFF, 0, 0]), None);
        // Valid header, but no second frame after it.
        let mut one = mp3_frames(1);
        one.extend([0x41u8; 20]);
        assert_eq!(sniff_mime(&one), None);
    }

    #[test]
    fn mp3_without_id3_is_recognized() {
        assert_eq!(sniff_mime(&mp3_frames(3)), Some("audio/mpeg"));
        assert_eq!(sniff_mime(&mp3_frames(3)[..512]), Some("audio/mpeg"));
        assert_eq!(
            sniff_mime(b"ID3\x04\x00\x00\x00\x00\x00\x00"),
            Some("audio/mpeg")
        );
    }

    #[test]
    fn audio_only_mp4_brands() {
        let ftyp = |major: &[u8], compat: &[&[u8]]| {
            let mut v = ((16 + 4 * compat.len()) as u32).to_be_bytes().to_vec();
            v.extend(b"ftyp");
            v.extend(major);
            v.extend([0, 0, 0, 0]);
            for c in compat {
                v.extend(*c);
            }
            v.extend([0, 0, 0, 8]);
            v.extend(b"free");
            v
        };
        assert_eq!(sniff_mime(&ftyp(b"M4A ", &[b"isom"])), Some("audio/mp4"));
        assert_eq!(
            sniff_mime(&ftyp(b"mp42", &[b"isom", b"M4A "])),
            Some("audio/mp4")
        );
        assert_eq!(
            sniff_mime(&ftyp(b"mp42", &[b"isom", b"mp41"])),
            Some("video/mp4")
        );
        assert_eq!(
            crate::filetype::detect(&ftyp(b"mp42", &[b"isom"]), "Skype_Dtmf_0.m4a").map(|t| t.kind),
            Some("audio")
        );
    }

    fn png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbImage::from_fn(w, h, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, ((x * y) % 256) as u8])
        });
        let mut out = Vec::new();
        image::DynamicImage::ImageRgb8(img)
            .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
            .expect("png");
        out
    }

    #[test]
    fn apple_audio_and_texture_formats() {
        assert_eq!(sniff_mime(b"caff\x00\x01\x00\x00desc"), Some("audio/x-caf"));
        assert_eq!(sniff_mime(b"FORM\x00\x01n\x14AIFCFVER"), Some("audio/aiff"));
        assert_eq!(
            sniff_mime(b"FORM\x00\x00\xa9\xb6AIFFCOMM"),
            Some("audio/aiff")
        );
        assert_eq!(sniff_mime(b"FORM\x00\x00\xa9\xb6ILBMBMHD"), None);
        assert_eq!(
            sniff_mime(b"\xABKTX 11\xBB\r\n\x1a\n\x01\x02\x03\x04"),
            Some("image/ktx")
        );
        assert_eq!(
            sniff_mime(b"\xABKTX 20\xBB\r\n\x1a\n\x00\x00"),
            Some("image/ktx2")
        );
        assert_eq!(
            sniff_mime(b"AAPL\r\n\x1a\nT\x00\x00\x00HEAD"),
            Some("image/x-apple-texture")
        );
        assert_eq!(
            make_thumb(b"\xABKTX 11\xBB\r\n\x1a\n\x01\x02\x03\x04"),
            None
        );
    }

    #[test]
    fn thumbs_are_small_and_deterministic() {
        let data = png(1200, 800);
        let a = make_thumb(&data).expect("thumb");
        let b = make_thumb(&data).expect("thumb");
        assert_eq!(a, b);
        assert!(a.len() <= MAX_THUMB_BYTES);
        assert_eq!(sniff_mime(&a), Some("image/jpeg"));
    }

    #[test]
    fn embedded_thumbnails() {
        let inner = make_thumb(&png(64, 48)).expect("thumb");
        // JPEG with EXIF IFD1 preview (II, IFD0 without entries, IFD1 with offset/length).
        let mut tiff = b"II*\0\x08\0\0\0".to_vec();
        tiff.extend_from_slice(&0u16.to_le_bytes());
        tiff.extend_from_slice(&14u32.to_le_bytes());
        tiff.extend_from_slice(&2u16.to_le_bytes());
        let data_off = 14 + 2 + 2 * 12 + 4;
        for (tag, val) in [(0x0201u16, data_off as u32), (0x0202, inner.len() as u32)] {
            tiff.extend_from_slice(&tag.to_le_bytes());
            tiff.extend_from_slice(&4u16.to_le_bytes());
            tiff.extend_from_slice(&1u32.to_le_bytes());
            tiff.extend_from_slice(&val.to_le_bytes());
        }
        tiff.extend_from_slice(&0u32.to_le_bytes());
        tiff.extend_from_slice(&inner);
        let mut jpeg = b"\xFF\xD8\xFF\xE1".to_vec();
        jpeg.extend_from_slice(&((tiff.len() + 8) as u16).to_be_bytes());
        jpeg.extend_from_slice(b"Exif\0\0");
        jpeg.extend_from_slice(&tiff);
        jpeg.extend_from_slice(b"\xFF\xDA\0\x02");
        assert_eq!(exif_thumbnail(&jpeg), Some(&inner[..]));
        assert!(thumb_for(&jpeg).is_some());

        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file(
            "docProps/thumbnail.jpeg",
            zip::write::SimpleFileOptions::default(),
        )
        .expect("zip");
        std::io::Write::write_all(&mut zip, &inner).expect("zip");
        let docx = zip.finish().expect("zip").into_inner();
        assert_eq!(office_thumbnail(&docx), Some(inner.clone()));
        assert!(thumb_for(&docx).is_some());

        // iWork package (Keynote/Pages/Numbers): preview `preview.jpg` at the root.
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file("preview.jpg", zip::write::SimpleFileOptions::default())
            .expect("zip");
        std::io::Write::write_all(&mut zip, &inner).expect("zip");
        let key = zip.finish().expect("zip").into_inner();
        assert_eq!(office_thumbnail(&key), Some(inner.clone()));
    }

    #[test]
    fn non_images_have_no_thumb() {
        assert!(make_thumb(b"hello world").is_none());
        assert!(make_thumb(b"\x89PNG\r\n\x1a\nbroken").is_none());
    }
}
