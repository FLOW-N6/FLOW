//! PDQ (256-bit perceptual hash for images) and colour signature for the similarity index
//! (ADR 0019).
//!
//! Port of the PDQ reference implementation (facebook/ThreatExchange, `pdq/python/pdqhashing`,
//! BSD licence; notice in `THIRD_PARTY_LICENSES.md`), bit-identical for the same luma input (test with
//! reference values below). Pipeline: RGB → luma → two X/Y box filters (Jarosz) → decimation to
//! 64×64 → quality (gradients) → DCT 64→16 → one bit per coefficient "greater than the median".
//! The eight rotations/mirrorings follow directly from the DCT values.
//!
//! The colour signature (4×4 grid of mean colours) separates recoloured variants that PDQ (only
//! brightness) sees as equal: "nearly the same" requires close shape and close colour.
//!
//! Transparency is composited onto white (what is hashed is what one sees); for images without an alpha channel
//! the hash is bit-identical to the reference. Images are first scaled down to at most 512×512 as in
//! the reference.

use image::imageops::FilterType;
use image::{DynamicImage, ImageReader};
use serde::Serialize;
use std::io::Cursor;

const LUMA_R: f64 = 0.299;
const LUMA_G: f64 = 0.587;
const LUMA_B: f64 = 0.114;
const JAROSZ_PASSES: usize = 2;
const JAROSZ_WINDOW_DIVISOR: usize = 128;
/// The reference scales down to at most 512×512 before hashing.
pub const MAX_INPUT_DIMENSION: u32 = 512;
/// Version of the computation (PDQ + colour signature); if it changes, everything is recomputed.
pub const VERSION: &str = "pdq-1+color-2";
/// Below this quality a PDQ hash says little (single-colour areas, icons).
pub const MIN_QUALITY: u8 = 50;

/// Similarity thresholds (PDQ distance in bits, colour distance 0–255).
pub const STRICT: u32 = 10;
pub const NORMAL: u32 = 20;
pub const SIMILAR: u32 = 31;
pub const COLOR_STRICT: u32 = 8;
pub const COLOR_NORMAL: u32 = 16;

/// Order of the eight variants in [`Perceptual::dihedral`].
pub const DIHEDRAL: [&str; 8] = [
    "original",
    "rotate90",
    "rotate180",
    "rotate270",
    "flipX",
    "flipY",
    "flipPlus1",
    "flipMinus1",
];

/// Perceptual hash of an image.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Perceptual {
    /// PDQ as 64 hex characters, highest 16-bit word first (format of the reference).
    pub pdq: String,
    /// The eight variants (order [`DIHEDRAL`]), the first is `pdq`.
    pub dihedral: Vec<String>,
    /// 0–100: how much structure the image has.
    pub quality: u8,
    /// 4×4 grid of mean colours, per cell R, G, B.
    pub color: Vec<u8>,
}

fn dct_matrix() -> &'static [[f64; 64]; 16] {
    static M: std::sync::OnceLock<[[f64; 64]; 16]> = std::sync::OnceLock::new();
    M.get_or_init(|| {
        let scale = (2.0f64 / 64.0).sqrt();
        let mut m = [[0f64; 64]; 16];
        for (i, row) in m.iter_mut().enumerate() {
            for (j, v) in row.iter_mut().enumerate() {
                *v = scale
                    * ((std::f64::consts::PI / 2.0 / 64.0)
                        * (i as f64 + 1.0)
                        * (2.0 * j as f64 + 1.0))
                        .cos();
            }
        }
        m
    })
}

fn jarosz_window_size(dimension: usize) -> usize {
    dimension.div_ceil(JAROSZ_WINDOW_DIVISOR)
}

#[allow(clippy::too_many_arguments)]
fn box_1d(
    input: &[f64],
    in_start: usize,
    output: &mut [f64],
    out_start: usize,
    length: usize,
    stride: usize,
    full_window: usize,
) {
    let half_window = (full_window + 2) / 2;
    let phase1 = half_window - 1;
    let phase2 = full_window - half_window + 1;
    let phase3 = length.saturating_sub(full_window);
    let phase4 = half_window - 1;
    let (mut li, mut ri, mut oi) = (0usize, 0usize, 0usize);
    let mut sum = 0f64;
    let mut current = 0f64;
    for _ in 0..phase1 {
        sum += input[in_start + ri];
        current += 1.0;
        ri += stride;
    }
    for _ in 0..phase2 {
        sum += input[in_start + ri];
        current += 1.0;
        output[out_start + oi] = sum / current;
        ri += stride;
        oi += stride;
    }
    for _ in 0..phase3 {
        sum += input[in_start + ri];
        sum -= input[in_start + li];
        output[out_start + oi] = sum / current;
        li += stride;
        ri += stride;
        oi += stride;
    }
    for _ in 0..phase4 {
        sum -= input[in_start + li];
        current -= 1.0;
        output[out_start + oi] = sum / current;
        li += stride;
        oi += stride;
    }
}

fn jarosz_filter(b1: &mut [f64], b2: &mut [f64], rows: usize, cols: usize) {
    let along_rows = jarosz_window_size(cols);
    let along_cols = jarosz_window_size(rows);
    for _ in 0..JAROSZ_PASSES {
        for i in 0..rows {
            box_1d(b1, i * cols, b2, i * cols, cols, 1, along_rows);
        }
        for j in 0..cols {
            box_1d(b2, j, b1, j, rows, cols, along_cols);
        }
    }
}

fn decimate(input: &[f64], rows: usize, cols: usize) -> Vec<f64> {
    let mut out = vec![0f64; 64 * 64];
    for i in 0..64 {
        let ini = (((i as f64 + 0.5) * rows as f64) / 64.0).floor() as usize;
        for j in 0..64 {
            let inj = (((j as f64 + 0.5) * cols as f64) / 64.0).floor() as usize;
            out[i * 64 + j] = input[ini * cols + inj];
        }
    }
    out
}

fn quality(b: &[f64]) -> u8 {
    let mut sum = 0f64;
    for i in 0..63 {
        for j in 0..64 {
            let d = (((b[i * 64 + j] - b[(i + 1) * 64 + j]) * 100.0) / 255.0).trunc();
            sum += d.abs();
        }
    }
    for i in 0..64 {
        for j in 0..63 {
            let d = (((b[i * 64 + j] - b[i * 64 + j + 1]) * 100.0) / 255.0).trunc();
            sum += d.abs();
        }
    }
    (sum / 90.0).trunc().min(100.0) as u8
}

fn dct_64_to_16(a: &[f64]) -> [f64; 256] {
    let m = dct_matrix();
    let mut t = vec![0f64; 16 * 64];
    for i in 0..16 {
        for j in 0..64 {
            let mut tij = 0f64;
            for k in 0..64 {
                tij += m[i][k] * a[k * 64 + j];
            }
            t[i * 64 + j] = tij;
        }
    }
    let mut b = [0f64; 256];
    for i in 0..16 {
        for j in 0..16 {
            let mut sum = 0f64;
            for k in 0..64 {
                sum += t[i * 64 + k] * m[j][k];
            }
            b[i * 16 + j] = sum;
        }
    }
    b
}

/// Median after Torben (like the reference).
fn torben_median(m: &[f64]) -> f64 {
    let n = m.len();
    let midn = n.div_ceil(2);
    let (mut min, mut max) = (m[0], m[0]);
    for &v in m {
        min = min.min(v);
        max = max.max(v);
    }
    let (mut less, mut greater, mut equal);
    let (mut guess, mut maxltguess, mut mingtguess);
    loop {
        guess = (min + max) / 2.0;
        less = 0;
        greater = 0;
        equal = 0;
        maxltguess = min;
        mingtguess = max;
        for &v in m {
            if v < guess {
                less += 1;
                if v > maxltguess {
                    maxltguess = v;
                }
            } else if v > guess {
                greater += 1;
                if v < mingtguess {
                    mingtguess = v;
                }
            } else {
                equal += 1;
            }
        }
        if less <= midn && greater <= midn {
            break;
        }
        if less > greater {
            max = maxltguess;
        } else {
            min = mingtguess;
        }
    }
    if less >= midn {
        maxltguess
    } else if less + equal >= midn {
        guess
    } else {
        mingtguess
    }
}

fn to_hex(dct: &[f64; 256]) -> String {
    let median = torben_median(dct);
    let mut words = [0u16; 16];
    for (k, v) in dct.iter().enumerate() {
        if *v > median {
            words[k >> 4] |= 1 << (k & 15);
        }
    }
    words.iter().rev().map(|w| format!("{w:04x}")).collect()
}

fn transform(a: &[f64; 256], f: impl Fn(usize, usize, f64) -> (usize, usize, f64)) -> [f64; 256] {
    let mut b = [0f64; 256];
    for i in 0..16 {
        for j in 0..16 {
            let (ti, tj, v) = f(i, j, a[i * 16 + j]);
            b[ti * 16 + tj] = v;
        }
    }
    b
}

/// Luma from RGB(A) pixels (3 or 4 channels, rows one after another).
pub fn luma_from_rgb(pixels: &[u8], width: usize, height: usize, channels: usize) -> Vec<f64> {
    (0..width * height)
        .map(|p| {
            let o = p * channels;
            LUMA_R * f64::from(pixels[o])
                + LUMA_G * f64::from(pixels[o + 1])
                + LUMA_B * f64::from(pixels[o + 2])
        })
        .collect()
}

fn dct_from_luma(luma: &[f64], width: usize, height: usize) -> ([f64; 256], u8) {
    let mut b1 = luma.to_vec();
    let mut b2 = vec![0f64; luma.len()];
    jarosz_filter(&mut b1, &mut b2, height, width);
    let b64 = decimate(&b1, height, width);
    (dct_64_to_16(&b64), quality(&b64))
}

/// PDQ plus the eight rotations/mirrorings from RGB(A) pixels.
pub fn dihedral_from_rgb(
    pixels: &[u8],
    width: usize,
    height: usize,
    channels: usize,
) -> Option<(Vec<String>, u8)> {
    if width == 0 || height == 0 || pixels.len() < width * height * channels || channels < 3 {
        return None;
    }
    let (a, q) = dct_from_luma(
        &luma_from_rgb(pixels, width, height, channels),
        width,
        height,
    );
    let odd = |n: usize| n & 1 == 1;
    let neg = |c: bool, v: f64| if c { -v } else { v };
    let v = vec![
        to_hex(&a),
        to_hex(&transform(&a, |i, j, v| (j, i, neg(!odd(j), v)))),
        to_hex(&transform(&a, |i, j, v| (i, j, neg(odd(i + j), v)))),
        to_hex(&transform(&a, |i, j, v| (j, i, neg(!odd(i), v)))),
        to_hex(&transform(&a, |i, j, v| (i, j, neg(!odd(i), v)))),
        to_hex(&transform(&a, |i, j, v| (i, j, neg(!odd(j), v)))),
        to_hex(&transform(&a, |i, j, v| (j, i, v))),
        to_hex(&transform(&a, |i, j, v| (j, i, neg(odd(i + j), v)))),
    ];
    Some((v, q))
}

/// 4×4 grid of mean colours (48 values) from RGB(A) pixels.
pub fn color_grid(pixels: &[u8], width: usize, height: usize, channels: usize) -> Vec<u8> {
    const G: usize = 4;
    let mut sums = [0f64; G * G * 3];
    let mut counts = [0f64; G * G];
    for y in 0..height {
        let gy = ((y * G) / height).min(G - 1);
        for x in 0..width {
            let gx = ((x * G) / width).min(G - 1);
            let cell = gy * G + gx;
            let o = (y * width + x) * channels;
            for c in 0..3 {
                sums[cell * 3 + c] += f64::from(pixels[o + c]);
            }
            counts[cell] += 1.0;
        }
    }
    let mut out = Vec::with_capacity(48);
    for cell in 0..G * G {
        for c in 0..3 {
            out.push(if counts[cell] > 0.0 {
                (sums[cell * 3 + c] / counts[cell] + 0.5).floor() as u8
            } else {
                0
            });
        }
    }
    out
}

/// Cell (x, y) of the grid under one of the eight rotations/mirrorings.
fn transform_cell(x: usize, y: usize, t: usize) -> (usize, usize) {
    let n = 3;
    match t {
        0 => (x, y),
        1 => (n - y, x),
        2 => (n - x, n - y),
        3 => (y, n - x),
        4 => (n - x, y),
        5 => (x, n - y),
        6 => (y, x),
        _ => (n - y, n - x),
    }
}

/// Strongest deviation of a colour channel in a cell (0–255), smallest over the eight
/// rotations/mirrorings of `b`.
pub fn color_distance(a: &[u8], b: &[u8]) -> Option<u32> {
    if a.len() != 48 || b.len() != 48 {
        return None;
    }
    let mut best = u32::MAX;
    for t in 0..8 {
        let mut worst = 0u32;
        'cells: for y in 0..4 {
            for x in 0..4 {
                let (tx, ty) = transform_cell(x, y, t);
                let ai = (y * 4 + x) * 3;
                let bi = (ty * 4 + tx) * 3;
                for c in 0..3 {
                    worst = worst.max(u32::from(a[ai + c].abs_diff(b[bi + c])));
                }
                if worst >= best {
                    break 'cells;
                }
            }
        }
        best = best.min(worst);
    }
    Some(best)
}

/// PDQ hash (64 hex) as four 64-bit words; `None` for an invalid value.
pub fn words(hex: &str) -> Option<[u64; 4]> {
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut w = [0u64; 4];
    for (i, x) in w.iter_mut().enumerate() {
        *x = u64::from_str_radix(&hex[i * 16..i * 16 + 16], 16).ok()?;
    }
    Some(w)
}

/// Hamming distance of two hashes in word form (0–256).
pub fn distance_words(a: &[u64; 4], b: &[u64; 4]) -> u32 {
    a.iter().zip(b).map(|(x, y)| (x ^ y).count_ones()).sum()
}

/// Hamming distance of two PDQ hashes (hex).
pub fn distance(a: &str, b: &str) -> Option<u32> {
    Some(distance_words(&words(a)?, &words(b)?))
}

/// Perceptual hash of a decoded image (scaled down to 512, transparency onto white).
/// The image as PDQ hashes it: scaled down to at most [`MAX_INPUT_DIMENSION`] (Lanczos3, as
/// the reference), otherwise unchanged. [`from_image`] of the result is the same as of `img`, so
/// callers that also need a smaller copy (thumbnail) scale the full image down only once.
pub fn downscaled(img: &DynamicImage) -> std::borrow::Cow<'_, DynamicImage> {
    if img.width() > MAX_INPUT_DIMENSION || img.height() > MAX_INPUT_DIMENSION {
        std::borrow::Cow::Owned(img.resize(
            MAX_INPUT_DIMENSION,
            MAX_INPUT_DIMENSION,
            FilterType::Lanczos3,
        ))
    } else {
        std::borrow::Cow::Borrowed(img)
    }
}

pub fn from_image(img: &DynamicImage) -> Option<Perceptual> {
    let small = downscaled(img);
    let (w, h) = (small.width() as usize, small.height() as usize);
    let rgb: Vec<u8> = if small.color().has_alpha() {
        let rgba = small.to_rgba8();
        rgba.pixels()
            .flat_map(|p| {
                let a = u16::from(p.0[3]);
                let over = |c: u8| ((u16::from(c) * a + 255 * (255 - a) + 127) / 255) as u8;
                [over(p.0[0]), over(p.0[1]), over(p.0[2])]
            })
            .collect()
    } else {
        small.to_rgb8().into_raw()
    };
    let (dihedral, quality) = dihedral_from_rgb(&rgb, w, h, 3)?;
    Some(Perceptual {
        pdq: dihedral[0].clone(),
        dihedral,
        quality,
        color: color_grid(&rgb, w, h, 3),
    })
}

/// Perceptual hash from image data (the thumbnail formats, without HEIC); `None` if not an image.
pub fn from_bytes(data: &[u8]) -> Option<Perceptual> {
    let img = ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .ok()?
        .decode()
        .ok()?;
    from_image(&img)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic test images (RGB), generated the same way as the reference values.
    fn bild(art: &str, w: usize, h: usize, seed: u32) -> Vec<u8> {
        let mut px = vec![0u8; w * h * 3];
        let mut s = seed;
        let mut zufall = || {
            s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            f64::from(s) / 4_294_967_296.0
        };
        let round = |v: f64| (v + 0.5).floor().clamp(0.0, 255.0) as u8;
        for y in 0..h {
            for x in 0..w {
                let o = (y * w + x) * 3;
                let (xf, yf) = (x as f64, y as f64);
                let (r, g, b) = match art {
                    "verlauf" => (
                        (xf * 255.0) / (w.max(2) - 1) as f64,
                        (yf * 255.0) / (h.max(2) - 1) as f64,
                        128.0 + 100.0 * (xf / 7.0).sin() * (yf / 5.0).cos(),
                    ),
                    "muster" => {
                        let k = ((x >> 5) + (y >> 5)) & 1;
                        let d = (xf - w as f64 / 3.0).hypot(yf - h as f64 / 2.0);
                        (
                            if k == 1 { 220.0 } else { 30.0 },
                            if d < h as f64 / 4.0 { 240.0 } else { 60.0 },
                            ((x ^ y) & 255) as f64,
                        )
                    }
                    _ => {
                        let r = zufall() * 255.0;
                        let g = zufall() * 255.0;
                        let b = zufall() * 255.0;
                        (r, g, b)
                    }
                };
                let n = (zufall() - 0.5) * 20.0;
                px[o] = round(r + n);
                px[o + 1] = round(g + n);
                px[o + 2] = round(b + n);
            }
        }
        px
    }

    #[test]
    fn matches_reference_values() {
        let cases = [
            (
                "verlauf",
                97,
                61,
                1,
                "51b2f7eb58e0176db3c26a22d20f6911cc8aeed2b84df6b22c0f030f61f02baf",
                "4af0182c4d7b04cf05a9a4275e5526f8e8d3859df4133aad52adccd2ceddacd2",
                "1fa54d79182e519a70bcf9720b8073adbc86d2c8a1466bf807f8b9879b88f987",
            ),
            (
                "muster",
                640,
                480,
                2,
                "5d5faaa8a82073df238989e40b8eeb5fe86e7c8a22717e0a1f89d4a4e46ed4a1",
                "24876e2839f26fa2e2987fa00a2860f70e0d6a5d24a76edf9bda687993d262d6",
                "30d22b782ca73af7b2cd2af54e6d35a25b582f0831f23b8a8e8f3d2cc6873382",
            ),
            (
                "rauschen",
                13,
                9,
                3,
                "5b701f25266cf9d6993aa59a5b14f867a4eb5a6542d50629f19bf0ca26c4a54e",
                "1d8d6c93358f64b3db409b6ce37221f614ae4e18e9d061d72c9d8c9c1d8dbe07",
                "48d839c641da31e69f15ce39b72774a341fb1b4dbc85348279c8d9c949d8eb52",
            ),
            (
                "muster",
                300,
                1000,
                5,
                "be0a4ab0ea25ee337656e633ee2ae623ee213a945e553a94ae2a3a94aa2a7a94",
                "25808000828a778af2df6057ffffffff4050b2cb778aa38a820ad78a8f0aca5f",
                "20d7d50aaa8a22dea78a3502aaaaaaaa1500a28a22dff6dfd75f82dfca5f9f0a",
            ),
        ];
        for (art, w, h, seed, original, rot90, flip_m1) in cases {
            let px = bild(art, w, h, seed);
            let (d, q) = dihedral_from_rgb(&px, w, h, 3).expect("pdq");
            assert_eq!(q, 100, "{art} {w}x{h}");
            assert_eq!(d[0], original, "{art} {w}x{h} original");
            assert_eq!(d[1], rot90, "{art} {w}x{h} rotate90");
            assert_eq!(d[7], flip_m1, "{art} {w}x{h} flipMinus1");
        }
    }

    #[test]
    fn flat_image_has_quality_zero() {
        let px = vec![128u8; 50 * 50 * 3];
        assert_eq!(dihedral_from_rgb(&px, 50, 50, 3).expect("pdq").1, 0);
    }

    #[test]
    fn distance_and_rotation() {
        assert_eq!(distance(&"0".repeat(64), &"f".repeat(64)), Some(256));
        assert_eq!(
            distance(&"0".repeat(64), &format!("{}3", "0".repeat(63))),
            Some(2)
        );
        assert_eq!(distance("xyz", &"0".repeat(64)), None);
        let (w, h) = (97, 61);
        let px = bild("verlauf", w, h, 1);
        // Rotated 90° clockwise: new image h×w.
        let mut rot = vec![0u8; px.len()];
        for y in 0..h {
            for x in 0..w {
                for c in 0..3 {
                    rot[(x * h + (h - 1 - y)) * 3 + c] = px[(y * w + x) * 3 + c];
                }
            }
        }
        let (orig, _) = dihedral_from_rgb(&px, w, h, 3).expect("pdq");
        let (r, _) = dihedral_from_rgb(&rot, h, w, 3).expect("pdq");
        let best = [1, 3]
            .iter()
            .filter_map(|i| distance(&orig[*i], &r[0]))
            .min()
            .expect("d");
        assert!(best <= SIMILAR, "{best}");
        assert!(distance(&orig[0], &r[0]).expect("d") > SIMILAR);
    }

    #[test]
    fn color_signature_separates_recoloured() {
        let a = vec![10u8; 48];
        let mut b = a.clone();
        b[5] = 200;
        assert_eq!(color_distance(&a, &a), Some(0));
        assert_eq!(color_distance(&a, &b), Some(190));
    }
}
