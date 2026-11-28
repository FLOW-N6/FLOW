//! Capture data of pictures (EXIF): camera, lens, exposure, capture time and position, read
//! from JPEG (APP1), TIFF-based files and HEIC/HEIF (item `Exif`). Only what the file states;
//! nothing is derived or corrected. The capture time is local time as written by the camera,
//! with its UTC offset when the file has one.

/// What a picture says about how it was taken. Every field is absent when the file has no such tag.
#[derive(Debug, Default, PartialEq)]
pub struct Exif {
    pub make: Option<String>,
    pub model: Option<String>,
    pub lens: Option<String>,
    pub software: Option<String>,
    /// `DateTimeOriginal` as written: `YYYY-MM-DD HH:MM:SS` (local time of the camera).
    pub taken_local: Option<String>,
    /// `OffsetTimeOriginal`, e.g. `+01:00`.
    pub offset: Option<String>,
    /// Capture time in UTC (seconds since 1970): only when the file states the offset.
    pub taken_utc: Option<i64>,
    /// Capture time as ISO text: `YYYY-MM-DDTHH:MM:SS` plus the offset when the file states it,
    /// else without zone (local time of the camera; `tz: local`, ADR 0088 addendum).
    pub taken_iso: Option<String>,
    /// Exposure time as written, e.g. `1/50`.
    pub exposure: Option<String>,
    pub f_number: Option<f64>,
    pub iso: Option<i64>,
    pub focal_length_mm: Option<f64>,
    pub flash_fired: Option<bool>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub altitude_m: Option<f64>,
    /// `GPSHPositioningError` in metres.
    pub gps_accuracy_m: Option<f64>,
}

impl Exif {
    fn is_empty(&self) -> bool {
        *self == Exif::default()
    }
}

/// EXIF block (TIFF structure) of a JPEG, a TIFF-based file or a HEIC/HEIF file.
fn tiff_of(data: &[u8]) -> Option<&[u8]> {
    if data.starts_with(b"\xFF\xD8") {
        let mut p = 2usize;
        loop {
            if data.get(p)? != &0xFF {
                return None;
            }
            let marker = *data.get(p + 1)?;
            let len = usize::from(u16::from_be_bytes([*data.get(p + 2)?, *data.get(p + 3)?]));
            if marker == 0xE1 && data.get(p + 4..p + 10)? == b"Exif\0\0" {
                // Cut off at the end of the buffer: the tags stand at the start of the block.
                return data.get(p + 10..(p + 2 + len).min(data.len()));
            }
            if marker == 0xDA || len < 2 {
                return None;
            }
            p += 2 + len;
        }
    }
    if data.starts_with(b"II*\0") || data.starts_with(b"MM\0*") {
        return Some(data);
    }
    let item = crate::heif::exif_item(data)?;
    // Item `Exif`: 4 bytes offset to the TIFF header, usually followed by "Exif\0\0".
    let skip = u32::from_be_bytes(item.get(..4)?.try_into().ok()?) as usize;
    item.get(4usize.checked_add(skip)?..)
}

struct Tiff<'a> {
    d: &'a [u8],
    le: bool,
}

impl Tiff<'_> {
    fn u16(&self, o: usize) -> Option<u16> {
        let b = [*self.d.get(o)?, *self.d.get(o + 1)?];
        Some(if self.le {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        })
    }
    fn u32(&self, o: usize) -> Option<u32> {
        let b: [u8; 4] = self.d.get(o..o.checked_add(4)?)?.try_into().ok()?;
        Some(if self.le {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        })
    }
    /// Entries of a directory: (tag, type, count, offset of the value field).
    fn entries(&self, ifd: usize) -> Vec<(u16, u16, usize, usize)> {
        let n = usize::from(self.u16(ifd).unwrap_or(0)).min(512);
        (0..n)
            .filter_map(|i| {
                let e = ifd + 2 + i * 12;
                Some((
                    self.u16(e)?,
                    self.u16(e + 2)?,
                    self.u32(e + 4)? as usize,
                    e + 8,
                ))
            })
            .collect()
    }
    /// Start of the value: in the entry when it fits into 4 bytes, else at the offset.
    fn at(&self, ty: u16, count: usize, field: usize) -> Option<usize> {
        let unit = match ty {
            1 | 2 | 7 => 1,
            3 => 2,
            4 | 9 => 4,
            5 | 10 => 8,
            _ => return None,
        };
        if count.checked_mul(unit)? <= 4 {
            Some(field)
        } else {
            Some(self.u32(field)? as usize)
        }
    }
    fn text(&self, ty: u16, count: usize, field: usize) -> Option<String> {
        if ty != 2 || count == 0 || count > 1024 {
            return None;
        }
        let o = self.at(ty, count, field)?;
        let raw = self.d.get(o..o.checked_add(count)?)?;
        let s = String::from_utf8_lossy(raw.split(|b| *b == 0).next()?)
            .trim()
            .to_string();
        (!s.is_empty()).then_some(s)
    }
    fn int(&self, ty: u16, count: usize, field: usize) -> Option<i64> {
        if count == 0 {
            return None;
        }
        match ty {
            3 => self.u16(self.at(ty, count, field)?).map(i64::from),
            4 => self.u32(self.at(ty, count, field)?).map(i64::from),
            _ => None,
        }
    }
    /// Rational number `i` of the value as (numerator, denominator).
    fn ratio(&self, ty: u16, count: usize, field: usize, i: usize) -> Option<(f64, f64)> {
        if (ty != 5 && ty != 10) || i >= count {
            return None;
        }
        let o = self.at(ty, count, field)?.checked_add(i * 8)?;
        let (a, b) = (self.u32(o)?, self.u32(o + 4)?);
        Some(if ty == 10 {
            (f64::from(a as i32), f64::from(b as i32))
        } else {
            (f64::from(a), f64::from(b))
        })
    }
    fn num(&self, ty: u16, count: usize, field: usize, i: usize) -> Option<f64> {
        let (a, b) = self.ratio(ty, count, field, i)?;
        (b != 0.0).then(|| a / b)
    }
}

/// `2025:12:19 23:41:10` → `2025-12-19 23:41:10` and its parts; None when it is no date
/// (cameras without a clock write zeros or blanks).
fn date_parts(s: &str) -> Option<(String, [i64; 6])> {
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let n = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let p = [
        n(0..4)?,
        n(5..7)?,
        n(8..10)?,
        n(11..13)?,
        n(14..16)?,
        n(17..19)?,
    ];
    let ok = p[0] >= 1970
        && (1..=12).contains(&p[1])
        && (1..=i64::from(crate::time::days_in_month(p[0], p[1] as u32))).contains(&p[2])
        && (0..24).contains(&p[3])
        && (0..60).contains(&p[4])
        && (0..61).contains(&p[5]);
    ok.then(|| {
        (
            format!(
                "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
                p[0], p[1], p[2], p[3], p[4], p[5]
            ),
            p,
        )
    })
}

/// `+01:00` → seconds east of UTC.
fn offset_seconds(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() != 6 || b[3] != b':' {
        return None;
    }
    let sign = match b[0] {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let (h, m) = (
        s.get(1..3)?.parse::<i64>().ok()?,
        s.get(4..6)?.parse::<i64>().ok()?,
    );
    (h <= 14 && m < 60).then_some(sign * (h * 3600 + m * 60))
}

/// Capture data from the beginning of a picture file (`data`: the first bytes, as many as were
/// read). None when the file has no EXIF block or none of the tags read here.
pub fn read(data: &[u8]) -> Option<Exif> {
    let d = tiff_of(data)?;
    let le = match d.get(..4)? {
        b"II*\0" => true,
        b"MM\0*" => false,
        _ => return None,
    };
    let t = Tiff { d, le };
    let mut x = Exif::default();
    let (mut exif_ifd, mut gps_ifd) = (None, None);
    for (tag, ty, n, f) in t.entries(t.u32(4)? as usize) {
        match tag {
            0x010F => x.make = t.text(ty, n, f),
            0x0110 => x.model = t.text(ty, n, f),
            0x0131 => x.software = t.text(ty, n, f),
            0x8769 => exif_ifd = t.int(ty, n, f),
            0x8825 => gps_ifd = t.int(ty, n, f),
            _ => {}
        }
    }
    let mut taken = None;
    if let Some(ifd) = exif_ifd {
        for (tag, ty, n, f) in t.entries(ifd as usize) {
            match tag {
                0x9003 => taken = t.text(ty, n, f).as_deref().and_then(date_parts),
                0x9011 => x.offset = t.text(ty, n, f).filter(|s| offset_seconds(s).is_some()),
                0x829A => {
                    // 0/x is no exposure time (would print as `1/inf`).
                    x.exposure =
                        t.ratio(ty, n, f, 0)
                            .filter(|r| r.0 > 0.0 && r.1 > 0.0)
                            .map(|(a, b)| {
                                if a >= b {
                                    format!("{}", a / b)
                                } else {
                                    format!("1/{}", (b / a).round())
                                }
                            });
                }
                0x829D => x.f_number = t.num(ty, n, f, 0),
                0x8827 => x.iso = t.int(ty, n, f),
                0x920A => x.focal_length_mm = t.num(ty, n, f, 0),
                0x9209 => x.flash_fired = t.int(ty, n, f).map(|v| v & 1 == 1),
                0xA002 => x.width = t.int(ty, n, f),
                0xA003 => x.height = t.int(ty, n, f),
                0xA434 => x.lens = t.text(ty, n, f),
                _ => {}
            }
        }
    }
    if let Some((text, p)) = taken {
        x.taken_utc = x.offset.as_deref().and_then(offset_seconds).map(|off| {
            crate::time::days_from_civil(p[0], p[1] as u32, p[2] as u32) * 86_400
                + p[3] * 3600
                + p[4] * 60
                + p[5]
                - off
        });
        x.taken_iso = Some(format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{}",
            p[0],
            p[1],
            p[2],
            p[3],
            p[4],
            p[5],
            x.offset
                .as_deref()
                .filter(|o| offset_seconds(o).is_some())
                .unwrap_or("")
        ));
        x.taken_local = Some(text);
    }
    if let Some(ifd) = gps_ifd {
        let (mut lat_ref, mut lon_ref, mut alt_ref) = (None, None, 0u8);
        let (mut lat, mut lon) = (None, None);
        let dms = |ty, n, f| -> Option<f64> {
            Some(
                t.num(ty, n, f, 0)?
                    + t.num(ty, n, f, 1)? / 60.0
                    + t.num(ty, n, f, 2).unwrap_or(0.0) / 3600.0,
            )
        };
        for (tag, ty, n, f) in t.entries(ifd as usize) {
            match tag {
                0x0001 => lat_ref = t.text(ty, n, f),
                0x0002 => lat = dms(ty, n, f),
                0x0003 => lon_ref = t.text(ty, n, f),
                0x0004 => lon = dms(ty, n, f),
                0x0005 => alt_ref = t.d.get(f).copied().unwrap_or(0),
                0x0006 => x.altitude_m = t.num(ty, n, f, 0),
                0x001F => x.gps_accuracy_m = t.num(ty, n, f, 0),
                _ => {}
            }
        }
        // A position needs both values and both hemispheres; 0/0 without a fix is no position.
        if let (Some(la), Some(lo), Some(lr), Some(or)) = (lat, lon, lat_ref, lon_ref) {
            let la = if lr.starts_with('S') { -la } else { la };
            let lo = if or.starts_with('W') { -lo } else { lo };
            if la.abs() <= 90.0 && lo.abs() <= 180.0 && (la != 0.0 || lo != 0.0) {
                x.latitude = Some(la);
                x.longitude = Some(lo);
            }
        }
        if x.latitude.is_none() {
            x.altitude_m = None;
            x.gps_accuracy_m = None;
        } else if alt_ref == 1 {
            x.altitude_m = x.altitude_m.map(|a| -a);
        }
    }
    (!x.is_empty()).then_some(x)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Days are checked per month and leap year; negative time parts are no date.
    #[test]
    fn date_parts_rejects_impossible_days() {
        assert!(date_parts("2025:12:19 23:41:10").is_some());
        assert!(date_parts("2024:02:29 00:00:00").is_some());
        assert!(date_parts("2000:02:29 00:00:00").is_some());
        assert!(date_parts("2023:02:29 00:00:00").is_none());
        assert!(date_parts("2100:02:29 00:00:00").is_none());
        assert!(date_parts("2025:02:31 12:00:00").is_none());
        assert!(date_parts("2025:04:31 12:00:00").is_none());
        assert!(date_parts("2025:01:31 12:00:00").is_some());
        assert!(date_parts("2025:01:01 -1:00:00").is_none());
        assert!(date_parts("0000:00:00 00:00:00").is_none());
    }

    /// Minimal little-endian EXIF block with IFD0, Exif IFD and GPS IFD.
    fn sample() -> Vec<u8> {
        fn put(d: &mut [u8], o: usize, tag: u16, ty: u16, n: u32, v: u32) {
            d[o..o + 2].copy_from_slice(&tag.to_le_bytes());
            d[o + 2..o + 4].copy_from_slice(&ty.to_le_bytes());
            d[o + 4..o + 8].copy_from_slice(&n.to_le_bytes());
            d[o + 8..o + 12].copy_from_slice(&v.to_le_bytes());
        }
        fn rat(d: &mut [u8], o: usize, a: u32, b: u32) {
            d[o..o + 4].copy_from_slice(&a.to_le_bytes());
            d[o + 4..o + 8].copy_from_slice(&b.to_le_bytes());
        }
        let mut d = vec![0u8; 512];
        d[..8].copy_from_slice(b"II*\0\x08\0\0\0");
        // IFD0 at 8: model, Exif IFD at 60, GPS IFD at 120.
        d[8] = 3;
        put(&mut d, 10, 0x0110, 2, 10, 200);
        put(&mut d, 22, 0x8769, 4, 1, 60);
        put(&mut d, 34, 0x8825, 4, 1, 120);
        d[60] = 4;
        put(&mut d, 62, 0x9003, 2, 20, 220);
        put(&mut d, 74, 0x9011, 2, 7, 250);
        put(&mut d, 86, 0x829A, 5, 1, 260);
        put(&mut d, 98, 0x8827, 3, 1, 400);
        d[120] = 4;
        put(&mut d, 122, 0x0001, 2, 2, u32::from(b'N'));
        put(&mut d, 134, 0x0002, 5, 3, 280);
        put(&mut d, 146, 0x0003, 2, 2, u32::from(b'E'));
        put(&mut d, 158, 0x0004, 5, 3, 310);
        d[200..209].copy_from_slice(b"iPhone 13");
        d[220..239].copy_from_slice(b"2025:12:19 23:41:10");
        d[250..256].copy_from_slice(b"+01:00");
        rat(&mut d, 260, 1, 50);
        rat(&mut d, 280, 47, 1);
        rat(&mut d, 288, 30, 1);
        rat(&mut d, 296, 0, 1);
        rat(&mut d, 310, 9, 1);
        rat(&mut d, 318, 15, 1);
        rat(&mut d, 326, 0, 1);
        d
    }

    #[test]
    fn reads_camera_time_and_position() {
        let x = read(&sample()).expect("test data");
        assert_eq!(x.model.as_deref(), Some("iPhone 13"));
        assert_eq!(x.taken_local.as_deref(), Some("2025-12-19 23:41:10"));
        assert_eq!(x.offset.as_deref(), Some("+01:00"));
        // 2025-12-19 22:41:10 UTC.
        assert_eq!(x.taken_utc, Some(1_766_184_070));
        assert_eq!(x.taken_iso.as_deref(), Some("2025-12-19T23:41:10+01:00"));
        assert_eq!(x.exposure.as_deref(), Some("1/50"));
        assert_eq!(x.iso, Some(400));
        assert_eq!(x.latitude, Some(47.5));
        assert_eq!(x.longitude, Some(9.25));
    }

    #[test]
    fn jpeg_wrapper_and_garbage() {
        let tiff = sample();
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1];
        jpeg.extend_from_slice(
            &u16::try_from(tiff.len() + 8)
                .expect("test data")
                .to_be_bytes(),
        );
        jpeg.extend_from_slice(b"Exif\0\0");
        jpeg.extend_from_slice(&tiff);
        assert_eq!(read(&jpeg).expect("test data").iso, Some(400));
        assert_eq!(read(b"\xFF\xD8\xFF\xDB\0\x04"), None);
        assert_eq!(read(b"II*\0\xFF\xFF\xFF\xFF"), None);
        assert_eq!(read(&[]), None);
    }

    #[test]
    fn zero_exposure_is_no_exposure() {
        let mut d = sample();
        d[260..264].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(read(&d).expect("test data").exposure, None);
    }

    /// Damaged EXIF blocks (truncated, bit flips, absurd offsets): no panic.
    #[test]
    fn damaged_blocks_do_not_panic() {
        for m in crate::value::corrupt_variants(&sample(), 3000) {
            let _ = read(&m);
        }
    }

    #[test]
    fn no_offset_means_no_utc_time() {
        let mut d = sample();
        d[250..256].copy_from_slice(b"      ");
        let x = read(&d).expect("test data");
        assert_eq!(x.taken_local.as_deref(), Some("2025-12-19 23:41:10"));
        assert_eq!(x.taken_utc, None);
        // Wall-clock time of the camera, zone unknown.
        assert_eq!(x.taken_iso.as_deref(), Some("2025-12-19T23:41:10"));
    }
}
