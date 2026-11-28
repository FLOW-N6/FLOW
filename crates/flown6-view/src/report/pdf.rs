//! PDF writer for reports in every script (ADR 0068).
//!
//! Text is laid out here and written with `krilla`: system fonts found by `fontdb`, a fallback
//! font chosen per character, runs shaped with `rustybuzz`, RTL runs reordered with the Unicode
//! bidi algorithm (`unicode-bidi`), lines broken at UAX #14 opportunities (`unicode-linebreak`)
//! on shaped widths. krilla embeds every used font once per document as a subset
//! (CIDFontType2/CIDFontType0, Identity-H) with a ToUnicode CMap, so the text stays searchable
//! and copyable. No font is bundled; without any usable system font `report::to_pdf` falls back
//! to the old Helvetica writer.

use super::{Block, Doc, Image, Uncovered};
use krilla::color::luma;
use krilla::geom::{Point, Size, Transform};
use krilla::num::NormalizedF32;
use krilla::page::PageSettings;
use krilla::paint::Fill;
use krilla::text::{Font, GlyphId, KrillaGlyph};
use krilla::{Document, SerializeSettings};
use rustybuzz::ttf_parser;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::{Arc, Mutex, OnceLock};
use unicode_bidi::ParagraphBidiInfo;
use unicode_script::{Script, UnicodeScript};

const W: f32 = 595.0;
const H: f32 = 842.0;
const M: f32 = 56.0;

// ---------------------------------------------------------------- fonts

/// Font families tried first, in this order, before every other installed face. Latin base
/// fonts come first (so Latin, Cyrillic, Greek and Vietnamese stay in one consistent face), then
/// the fonts each OS ships for Arabic/Persian/Urdu, Indic scripts, CJK and Korean, then
/// symbol/emoji fonts. Missing families are simply skipped.
const FAMILIES: &[&str] = &[
    // Latin base (Windows, macOS, Linux)
    "Segoe UI",
    "Arial",
    "Helvetica Neue",
    "Helvetica",
    "Liberation Sans",
    "DejaVu Sans",
    "Noto Sans",
    "Ubuntu",
    "Cantarell",
    "Roboto",
    // Arabic, Persian, Urdu
    "Tahoma",
    "Noto Naskh Arabic",
    "Noto Sans Arabic",
    "Geeza Pro",
    // Indic
    "Nirmala UI",
    "Noto Sans Devanagari",
    "Noto Sans Bengali",
    "Noto Sans Telugu",
    "Noto Sans Tamil",
    "Kohinoor Devanagari",
    "Kohinoor Bangla",
    "Kohinoor Telugu",
    "Devanagari Sangam MN",
    "Bangla Sangam MN",
    "Telugu Sangam MN",
    "Tamil Sangam MN",
    "Lohit Devanagari",
    "Lohit Bengali",
    "Lohit Telugu",
    "Lohit Tamil",
    "Mangal",
    "Vrinda",
    "Gautami",
    "Latha",
    // CJK, Korean
    "Microsoft YaHei",
    "Microsoft JhengHei",
    "Yu Gothic",
    "Meiryo",
    "Malgun Gothic",
    "PingFang SC",
    "Hiragino Sans",
    "Apple SD Gothic Neo",
    "Noto Sans CJK SC",
    "Noto Sans CJK JP",
    "Noto Sans CJK KR",
    "Noto Sans SC",
    "Noto Sans JP",
    "Noto Sans KR",
    "Source Han Sans SC",
    "WenQuanYi Micro Hei",
    "WenQuanYi Zen Hei",
    "Droid Sans Fallback",
    "NanumGothic",
    "SimSun",
    "MS Gothic",
    // Thai, African, historic, symbols, emoji
    "Leelawadee UI",
    "Ebrima",
    "Gadugi",
    "Segoe UI Historic",
    "Segoe UI Symbol",
    "Segoe UI Emoji",
    "Apple Color Emoji",
    "Noto Color Emoji",
    "Noto Sans Symbols",
    "Noto Sans Symbols 2",
    "Arial Unicode MS",
];

/// A loaded face: the shaping view (rustybuzz) and the PDF font (krilla) over the same bytes.
struct Face {
    rb: rustybuzz::Face<'static>,
    pdf: Font,
    upem: f32,
}

/// Weight of a text style: index into the fallback chains.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Weight {
    Regular = 0,
    Bold = 1,
}

/// Han glyph forms differ between Simplified Chinese, Traditional Chinese, Japanese and Korean
/// fonts. The report language picks which CJK fonts are tried first for CJK characters (the case
/// data itself carries no language).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum Cjk {
    Sc = 0,
    Tc = 1,
    Jp = 2,
    Kr = 3,
}

impl Cjk {
    /// From a UI language code (`ja`, `ko`, `zh-Hant`, …); everything else: Simplified Chinese.
    pub(crate) fn from_lang(lang: Option<&str>) -> Cjk {
        let l = lang.unwrap_or("").to_ascii_lowercase();
        if l == "ja" || l.starts_with("ja-") {
            Cjk::Jp
        } else if l == "ko" || l.starts_with("ko-") {
            Cjk::Kr
        } else if l.starts_with("zh-hant") || l == "zh-tw" || l == "zh-hk" || l == "zh-mo" {
            Cjk::Tc
        } else {
            Cjk::Sc
        }
    }

    /// Preferred CJK families (Windows, Noto/Linux, macOS).
    fn families(self) -> &'static [&'static str] {
        match self {
            Cjk::Jp => &[
                "Yu Gothic UI",
                "Yu Gothic",
                "Meiryo",
                "Noto Sans CJK JP",
                "Noto Sans JP",
                "Hiragino Sans",
                "Hiragino Kaku Gothic ProN",
            ],
            Cjk::Tc => &[
                "Microsoft JhengHei",
                "Microsoft JhengHei UI",
                "Noto Sans CJK TC",
                "Noto Sans TC",
                "PingFang TC",
            ],
            Cjk::Kr => &[
                "Malgun Gothic",
                "Noto Sans CJK KR",
                "Noto Sans KR",
                "Apple SD Gothic Neo",
            ],
            Cjk::Sc => &[
                "Microsoft YaHei",
                "Microsoft YaHei UI",
                "Noto Sans CJK SC",
                "Noto Sans SC",
                "PingFang SC",
            ],
        }
    }
}

/// Characters whose glyph form depends on the CJK locale: Han, kana, Hangul, Bopomofo, CJK
/// punctuation and full-width forms.
fn is_cjk(c: char) -> bool {
    matches!(
        c.script(),
        Script::Han | Script::Hiragana | Script::Katakana | Script::Hangul | Script::Bopomofo
    ) || matches!(c as u32, 0x3000..=0x303F | 0xFF00..=0xFFEF)
}

/// Installed fonts with per-character fallback. Loaded faces and the character → face decisions
/// are cached for the lifetime of the book (process-wide for the system fonts), so only the first
/// report pays for discovery and loading.
pub(crate) struct FontBook {
    db: fontdb::Database,
    /// Fallback order per weight: preferred families, then every other face.
    chains: [Vec<fontdb::ID>; 2],
    /// Preferred CJK faces per locale and weight (tried before the chain for CJK characters).
    cjk: [[Vec<fontdb::ID>; 2]; 4],
    /// Loaded faces; `None`: the face could not be parsed.
    loaded: HashMap<fontdb::ID, Option<Arc<Face>>>,
    /// First face in the chain that has a glyph for the character (`None`: no face has one).
    coverage: HashMap<(char, Weight, Cjk), Option<fontdb::ID>>,
}

impl FontBook {
    /// The fonts of this machine: system font directories (Windows `%SYSTEMROOT%\Fonts` and the
    /// per-user font folders; macOS `/Library/Fonts`, `/System/Library/Fonts`, `~/Library/Fonts`;
    /// Linux via fontconfig, else `/usr/share/fonts`, `~/.local/share/fonts` …) plus the
    /// directories in `FLOWN6_FONT_DIRS` (path list), e.g. fonts copied next to a portable case.
    pub(crate) fn system() -> &'static Mutex<FontBook> {
        static BOOK: OnceLock<Mutex<FontBook>> = OnceLock::new();
        BOOK.get_or_init(|| {
            let mut db = fontdb::Database::new();
            db.load_system_fonts();
            if let Some(dirs) = std::env::var_os("FLOWN6_FONT_DIRS") {
                for dir in std::env::split_paths(&dirs) {
                    db.load_fonts_dir(dir);
                }
            }
            Mutex::new(FontBook::new(db))
        })
    }

    pub(crate) fn new(db: fontdb::Database) -> FontBook {
        let named = |names: &[&str], weight: fontdb::Weight| {
            let mut ids: Vec<fontdb::ID> = vec![];
            for name in names {
                let q = fontdb::Query {
                    families: &[fontdb::Family::Name(name)],
                    weight,
                    stretch: fontdb::Stretch::Normal,
                    style: fontdb::Style::Normal,
                };
                if let Some(id) = db.query(&q).filter(|id| !ids.contains(id)) {
                    ids.push(id);
                }
            }
            ids
        };
        let chain = |weight: fontdb::Weight| {
            let mut ids = named(FAMILIES, weight);
            // Every other face, upright and closest in weight first; by family name for a
            // deterministic order.
            let mut rest: Vec<&fontdb::FaceInfo> =
                db.faces().filter(|f| !ids.contains(&f.id)).collect();
            rest.sort_by_key(|f| {
                (
                    f.style != fontdb::Style::Normal,
                    (f.weight.0 as i32 - weight.0 as i32).abs(),
                    f.families.first().map(|n| n.0.clone()).unwrap_or_default(),
                    f.post_script_name.clone(),
                )
            });
            ids.extend(rest.into_iter().map(|f| f.id));
            ids
        };
        let cjk = [Cjk::Sc, Cjk::Tc, Cjk::Jp, Cjk::Kr].map(|c| {
            [fontdb::Weight::NORMAL, fontdb::Weight::BOLD].map(|w| named(c.families(), w))
        });
        FontBook {
            chains: [chain(fontdb::Weight::NORMAL), chain(fontdb::Weight::BOLD)],
            cjk,
            db,
            loaded: HashMap::new(),
            coverage: HashMap::new(),
        }
    }

    fn load(&mut self, id: fontdb::ID) -> Option<Arc<Face>> {
        if let Some(f) = self.loaded.get(&id) {
            return f.clone();
        }
        let face = self
            .db
            .with_face_data(id, |data, index| (data.to_vec(), index))
            .and_then(|(data, index)| {
                // Leaked on purpose: a loaded face lives as long as the book (for the system fonts
                // the process), and shaping needs a face that borrows its bytes.
                let data: &'static [u8] = Box::leak(data.into_boxed_slice());
                let rb = rustybuzz::Face::from_slice(data, index)?;
                let pdf = Font::new(data.into(), index)?;
                let upem = rb.units_per_em() as f32;
                Some(Arc::new(Face { rb, pdf, upem }))
            });
        self.loaded.insert(id, face.clone());
        face
    }

    /// Does the face have a glyph for `c`? Faces not loaded yet are only parsed (memory-mapped).
    fn covers(&self, id: fontdb::ID, c: char) -> bool {
        match self.loaded.get(&id) {
            Some(Some(f)) => f.rb.glyph_index(c).is_some(),
            Some(None) => false,
            None => self
                .db
                .with_face_data(id, |data, index| {
                    ttf_parser::Face::parse(data, index)
                        .ok()
                        .and_then(|f| f.glyph_index(c))
                        .is_some()
                })
                .unwrap_or(false),
        }
    }

    /// First face in the fallback chain with a glyph for `c`; for CJK characters the preferred
    /// fonts of the locale `cjk` come first.
    fn face_for(&mut self, c: char, weight: Weight, cjk: Cjk) -> Option<fontdb::ID> {
        let cjk = if is_cjk(c) { cjk } else { Cjk::Sc };
        if let Some(hit) = self.coverage.get(&(c, weight, cjk)) {
            return *hit;
        }
        let preferred: &[fontdb::ID] = if is_cjk(c) {
            &self.cjk[cjk as usize][weight as usize]
        } else {
            &[]
        };
        let hit = preferred
            .iter()
            .chain(&self.chains[weight as usize])
            .copied()
            .find(|id| self.covers(*id, c));
        let hit = match hit {
            Some(id) if self.load(id).is_some() => Some(id),
            _ => None,
        };
        self.coverage.insert((c, weight, cjk), hit);
        hit
    }

    /// Latin base face of a weight; `None` if no installed font can show basic Latin.
    fn base(&mut self, weight: Weight) -> Option<fontdb::ID> {
        let id = self.face_for('A', weight, Cjk::Sc)?;
        ['a', '0'].iter().all(|c| self.covers(id, *c)).then_some(id)
    }
}

// ---------------------------------------------------------------- shaping and line breaking

/// Glyphs of one face in visual order, ready for `Surface::draw_glyphs`.
struct Run {
    face: Arc<Face>,
    glyphs: Vec<KrillaGlyph>,
}

/// One laid-out line: runs in visual order; glyph text ranges point into `text`.
struct Line {
    text: Arc<str>,
    runs: Vec<Run>,
    width: f32,
    rtl: bool,
}

/// A shaped segment: one face, one script, one bidi level.
struct Segment {
    range: Range<usize>,
    face: Arc<Face>,
    /// No installed font covers these characters: .notdef boxes of the base face. Each laid-out
    /// piece becomes one cluster, so the PDF gives it one `ActualText` with its real text.
    uncovered: bool,
    /// Glyphs in visual order with absolute text ranges; advances in em.
    glyphs: Vec<KrillaGlyph>,
}

struct Shaper<'a> {
    book: &'a mut FontBook,
    /// Latin base face per weight; also used where no installed font has a glyph (.notdef).
    base: [(fontdb::ID, Arc<Face>); 2],
    /// CJK locale of the report (Han glyph forms).
    cjk: Cjk,
}

/// Control characters and line/paragraph separators become spaces (one paragraph per block).
fn clean(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
                ' '
            } else {
                c
            }
        })
        .collect()
}

impl Shaper<'_> {
    fn face(&mut self, id: fontdb::ID, weight: Weight) -> Arc<Face> {
        self.book
            .load(id)
            .unwrap_or_else(|| self.base[weight as usize].1.clone())
    }

    /// Shape a paragraph: split it into segments of one face, script and bidi level.
    fn segments(
        &mut self,
        text: &str,
        bidi: Option<&ParagraphBidiInfo>,
        weight: Weight,
    ) -> Vec<Segment> {
        let base = self.base[weight as usize].0;
        let mut out = vec![];
        // (start, face, script, rtl, uncovered) of the open segment
        let mut cur: Option<(usize, fontdb::ID, Script, bool, bool)> = None;
        for (i, c) in text.char_indices() {
            // Bidi isolates around inserted values steer the ordering (levels above) but get no
            // glyph and no place in the text layer: a hash copied from the report is the hash.
            if super::text::is_bidi_control(c) {
                if let Some((start, f, s, r, u)) = cur.take() {
                    out.push(self.shape(text, start..i, f, (s, r, u), weight));
                }
                continue;
            }
            let script = c.script();
            let rtl = bidi.is_some_and(|b| b.levels[i].is_rtl());
            let prev = cur.map(|s| (s.1, s.4));
            let (face, uncovered) = match prev {
                // Combining marks, ZWJ/ZWNJ, variation selectors stay with their base character;
                // spaces and punctuation stay in the current face if it has them.
                Some(p) if script == Script::Inherited => p,
                Some((p, false)) if script == Script::Common && self.book.covers(p, c) => {
                    (p, false)
                }
                _ => match self.book.face_for(c, weight, self.cjk) {
                    Some(f) => (f, false),
                    // Whitespace and controls without any glyph are no missing character.
                    None => (base, super::needs_glyph(c)),
                },
            };
            let real =
                |s: Script| !matches!(s, Script::Common | Script::Inherited | Script::Unknown);
            match &mut cur {
                Some((_, f, s, r, u))
                    if *f == face
                        && *r == rtl
                        && *u == uncovered
                        && (!real(script) || !real(*s) || *s == script) =>
                {
                    if !real(*s) && real(script) {
                        *s = script;
                    }
                }
                _ => {
                    if let Some((start, f, s, r, u)) = cur.take() {
                        out.push(self.shape(text, start..i, f, (s, r, u), weight));
                    }
                    cur = Some((i, face, script, rtl, uncovered));
                }
            }
        }
        if let Some((start, f, s, r, u)) = cur {
            out.push(self.shape(text, start..text.len(), f, (s, r, u), weight));
        }
        out
    }

    fn shape(
        &mut self,
        text: &str,
        range: Range<usize>,
        id: fontdb::ID,
        // Script, right to left, no font covers the characters (see `Segment::uncovered`).
        (script, rtl, uncovered): (Script, bool, bool),
        weight: Weight,
    ) -> Segment {
        let face = self.face(id, weight);
        let mut buf = rustybuzz::UnicodeBuffer::new();
        buf.push_str(&text[range.clone()]);
        buf.set_direction(if rtl {
            rustybuzz::Direction::RightToLeft
        } else {
            rustybuzz::Direction::LeftToRight
        });
        if let Ok(tag) = <[u8; 4]>::try_from(script.short_name().as_bytes())
            && let Some(s) = rustybuzz::Script::from_iso15924_tag(ttf_parser::Tag::from_bytes(&tag))
        {
            buf.set_script(s);
        }
        buf.guess_segment_properties();
        let shaped = rustybuzz::shape(&face.rb, &[], buf);
        let infos = shaped.glyph_infos();
        let pos = shaped.glyph_positions();
        let len = range.len();
        // Cluster end: the next larger cluster value in logical order (glyphs are in visual
        // order, i.e. reversed for RTL).
        let mut starts: Vec<usize> = infos.iter().map(|g| g.cluster as usize).collect();
        starts.sort_unstable();
        starts.dedup();
        let end_of = |s: usize| match starts.binary_search(&s) {
            Ok(i) => starts.get(i + 1).copied().unwrap_or(len),
            Err(_) => len,
        };
        let u = face.upem;
        let glyphs = infos
            .iter()
            .zip(pos)
            .map(|(g, p)| {
                let s = g.cluster as usize;
                KrillaGlyph::new(
                    GlyphId::new(g.glyph_id),
                    p.x_advance as f32 / u,
                    p.x_offset as f32 / u,
                    p.y_offset as f32 / u,
                    p.y_advance as f32 / u,
                    range.start + s..range.start + end_of(s),
                    None,
                )
            })
            .collect();
        Segment {
            range,
            face,
            uncovered,
            glyphs,
        }
    }

    /// Lay out a paragraph into lines of at most `width` pt at font size `size`.
    fn layout(&mut self, text: &str, weight: Weight, size: f32, width: f32) -> Vec<Line> {
        let text = clean(text);
        if text.trim().is_empty() {
            return vec![];
        }
        let bidi = ParagraphBidiInfo::new(&text, None);
        let bidi = (!bidi.is_pure_ltr).then_some(bidi);
        let segments = self.segments(&text, bidi.as_ref(), weight);

        // Advance per byte at the cluster start; prefix sums give the width of any range.
        let mut adv = vec![0f32; text.len() + 1];
        let mut cluster_start = vec![false; text.len() + 1];
        for seg in &segments {
            for g in &seg.glyphs {
                adv[g.text_range.start] += g.x_advance * size;
                cluster_start[g.text_range.start] = true;
            }
        }
        cluster_start[text.len()] = true;
        let mut prefix = vec![0f32; text.len() + 1];
        for i in 0..text.len() {
            prefix[i + 1] = prefix[i] + adv[i];
        }
        let trim_end = |a: usize, b: usize| a + text[a..b].trim_end().len();
        let w = |a: usize, b: usize| prefix[trim_end(a, b)] - prefix[a];

        let mut ranges: Vec<Range<usize>> = vec![];
        let mut start = 0;
        let mut last_ok: Option<usize> = None;
        for (pos, _) in unicode_linebreak::linebreaks(&text) {
            if w(start, pos) <= width {
                last_ok = Some(pos);
                continue;
            }
            if let Some(b) = last_ok.filter(|b| *b > start) {
                ranges.push(start..b);
                start = b;
            }
            // A single word longer than the line: break between clusters.
            while w(start, pos) > width {
                let mut cut = None;
                for e in start + 1..pos {
                    if !cluster_start[e] || !text.is_char_boundary(e) {
                        continue;
                    }
                    if prefix[e] - prefix[start] > width {
                        if cut.is_none() {
                            cut = Some(e);
                        }
                        break;
                    }
                    cut = Some(e);
                }
                let Some(e) = cut else { break };
                ranges.push(start..e);
                start = e;
            }
            last_ok = Some(pos);
        }
        if start < text.len() {
            ranges.push(start..text.len());
        }

        let shared: Arc<str> = Arc::from(text.as_str());
        let para_rtl = bidi.as_ref().is_some_and(|b| b.paragraph_level.is_rtl());
        ranges
            .into_iter()
            .filter_map(|r| {
                let line = r.start..trim_end(r.start, r.end);
                if line.is_empty() {
                    return None;
                }
                // Visual order of the level runs (rule L2); LTR text is one run.
                let runs: Vec<(Range<usize>, bool)> = match &bidi {
                    Some(b) => {
                        let (levels, runs) = b.visual_runs(line.clone());
                        runs.into_iter()
                            .map(|run| {
                                let rtl = levels[run.start].is_rtl();
                                (run, rtl)
                            })
                            .collect()
                    }
                    None => vec![(line.clone(), false)],
                };
                let mut out = vec![];
                let mut width = 0.0;
                for (run, rtl) in runs {
                    let mut segs: Vec<&Segment> = segments
                        .iter()
                        .filter(|s| s.range.start < run.end && run.start < s.range.end)
                        .collect();
                    if rtl {
                        segs.reverse();
                    }
                    for s in segs {
                        let mut glyphs: Vec<KrillaGlyph> = s
                            .glyphs
                            .iter()
                            .filter(|g| run.contains(&g.text_range.start))
                            .cloned()
                            .collect();
                        if glyphs.is_empty() {
                            continue;
                        }
                        if s.uncovered {
                            // All .notdef glyphs share glyph id 0, so the font's ToUnicode map can
                            // name only one character for them. As one cluster the piece gets an
                            // `ActualText` with exactly its characters (krilla spans clusters of
                            // several glyphs), and the text layer keeps "证据" instead of losing
                            // all but the first box's character.
                            let lo = glyphs.iter().map(|g| g.text_range.start).min();
                            let hi = glyphs.iter().map(|g| g.text_range.end).max();
                            if let (Some(lo), Some(hi)) = (lo, hi) {
                                for g in &mut glyphs {
                                    g.text_range = lo..hi;
                                }
                            }
                        }
                        width += glyphs.iter().map(|g| g.x_advance * size).sum::<f32>();
                        out.push(Run {
                            face: s.face.clone(),
                            glyphs,
                        });
                    }
                }
                Some(Line {
                    text: shared.clone(),
                    runs: out,
                    width,
                    rtl: para_rtl,
                })
            })
            .collect()
    }
}

// ---------------------------------------------------------------- pages

struct Style {
    bold: bool,
    size: f32,
    indent: f32,
    gray: f32,
    before: f32,
    /// Right-align right-to-left paragraphs in the column. Off for chat messages: their left
    /// edge (indent) shows whether a message is incoming or outgoing.
    rtl_right: bool,
}

enum Op {
    /// A line; `x` is its left edge, `y` the baseline (PDF coordinates, from the bottom).
    Text {
        x: f32,
        y: f32,
        size: f32,
        gray: f32,
        line: Line,
    },
    /// Image with its lower left corner at (`x`, `y`).
    Image {
        img: usize,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
    },
}

struct Pages<'a, 'b> {
    shaper: Shaper<'b>,
    images: Vec<&'a Image>,
    pages: Vec<Vec<Op>>,
    cur: Vec<Op>,
    y: f32,
}

impl Pages<'_, '_> {
    fn emit(&mut self, s: &Style, text: &str) {
        let weight = if s.bold {
            Weight::Bold
        } else {
            Weight::Regular
        };
        let width = W - 2.0 * M - s.indent;
        for (i, line) in self
            .shaper
            .layout(text, weight, s.size, width)
            .into_iter()
            .enumerate()
        {
            let step = s.size * 1.35 + if i == 0 { s.before } else { 0.0 };
            if self.y - step < M {
                self.pages.push(std::mem::take(&mut self.cur));
                self.y = H - M;
            }
            self.y -= step;
            let x = if line.rtl && s.rtl_right {
                W - M - line.width
            } else {
                M + s.indent
            };
            self.cur.push(Op::Text {
                x,
                y: self.y,
                size: s.size,
                gray: s.gray,
                line,
            });
        }
    }
}

fn style(bold: bool, size: f32, indent: f32, gray: f32, before: f32) -> Style {
    Style {
        bold,
        size,
        indent,
        gray,
        before,
        rtl_right: true,
    }
}

fn draw_line(
    surface: &mut krilla::surface::Surface,
    x: f32,
    y: f32,
    size: f32,
    gray: f32,
    line: &Line,
) {
    surface.set_fill(Some(Fill {
        paint: luma::Color::new((gray.clamp(0.0, 1.0) * 255.0).round() as u8).into(),
        opacity: NormalizedF32::ONE,
        rule: Default::default(),
    }));
    let mut x = x;
    for run in &line.runs {
        surface.draw_glyphs(
            Point::from_xy(x, H - y),
            &run.glyphs,
            run.face.pdf.clone(),
            &line.text,
            size,
            false,
        );
        x += run.glyphs.iter().map(|g| g.x_advance * size).sum::<f32>();
    }
}

/// Render the report with the fonts of `book`. Err: no usable font (the caller falls back to
/// Helvetica) or krilla failed.
#[cfg(test)]
pub(crate) fn render(doc: &Doc, book: &mut FontBook, cjk: Cjk) -> Result<Vec<u8>, String> {
    render_checked(doc, book, cjk).map(|(pdf, _)| pdf)
}

/// Characters of the report that no face of `book` covers (ADR 0068 addendum): counted before
/// the layout, so the warning can stand under the title.
pub(crate) fn uncovered(doc: &Doc, book: &mut FontBook, cjk: Cjk) -> Uncovered {
    let mut u = Uncovered::default();
    for t in doc.texts() {
        for c in t.chars().filter(|c| super::needs_glyph(*c)) {
            if book.face_for(c, Weight::Regular, cjk).is_none() {
                u.add(c);
            }
        }
    }
    u
}

/// Like [`render`], also returning the characters no installed font covers; with any, a warning
/// line under the title names them (as code points) and how many there are.
pub(crate) fn render_checked(
    doc: &Doc,
    book: &mut FontBook,
    cjk: Cjk,
) -> Result<(Vec<u8>, Uncovered), String> {
    let (Some(regular), bold) = (book.base(Weight::Regular), book.base(Weight::Bold)) else {
        return Err("no installed font covers basic Latin".into());
    };
    let bold = bold.unwrap_or(regular);
    let (Some(rf), Some(bf)) = (book.load(regular), book.load(bold)) else {
        return Err("the Latin base font cannot be loaded".into());
    };
    let missing = uncovered(doc, book, cjk);
    let mut note = (missing.count > 0).then(|| {
        let n = missing.note(&doc.uncovered_note);
        // A translated warning in a script without a font would itself be boxes: then English.
        if n.chars()
            .filter(|c| super::needs_glyph(*c))
            .all(|c| book.face_for(c, Weight::Bold, cjk).is_some())
        {
            n
        } else {
            missing.note("")
        }
    });
    let mut p = Pages {
        shaper: Shaper {
            book,
            base: [(regular, rf), (bold, bf)],
            cjk,
        },
        images: vec![],
        pages: vec![],
        cur: vec![],
        y: H - M,
    };
    for b in &doc.blocks {
        match b {
            Block::Title(t) => {
                p.emit(&style(true, 18.0, 0.0, 0.1, 0.0), t);
                if let Some(n) = note.take() {
                    p.emit(&style(true, 9.0, 0.0, 0.1, 6.0), &n);
                }
            }
            Block::Meta(t) => p.emit(&style(false, 8.5, 0.0, 0.4, 4.0), t),
            Block::Heading(t) => p.emit(&style(true, 13.0, 0.0, 0.1, 10.0), t),
            Block::Sub(t) => p.emit(&style(true, 10.5, 0.0, 0.25, 6.0), t),
            Block::Item(t) => p.emit(&style(false, 9.5, 8.0, 0.1, 3.0), t),
            Block::Detail(t) => p.emit(&style(false, 8.0, 16.0, 0.45, 0.0), t),
            Block::Bubble {
                outgoing,
                head,
                text,
            } => {
                let indent = if *outgoing { 150.0 } else { 8.0 };
                let chat = |s: Style| Style {
                    rtl_right: false,
                    ..s
                };
                p.emit(&chat(style(true, 8.0, indent, 0.4, 4.0)), head);
                p.emit(&chat(style(false, 9.5, indent, 0.1, 0.0)), text);
            }
            Block::Image(img) => {
                // At most 150 × 110 pt, aspect ratio preserved.
                let scale = (150.0 / img.width as f32)
                    .min(110.0 / img.height as f32)
                    .min(1.0);
                let (w, h) = (img.width as f32 * scale, img.height as f32 * scale);
                if p.y - h - 4.0 < M {
                    p.pages.push(std::mem::take(&mut p.cur));
                    p.y = H - M;
                }
                p.y -= h + 4.0;
                p.cur.push(Op::Image {
                    img: p.images.len(),
                    x: M + 16.0,
                    y: p.y,
                    w,
                    h,
                });
                p.images.push(img);
                p.emit(&style(false, 7.5, 16.0, 0.45, 0.0), &img.caption);
            }
            Block::Note { head, text } => {
                p.emit(&style(true, 8.0, 24.0, 0.3, 3.0), head);
                for line in text.lines() {
                    p.emit(&style(false, 9.0, 24.0, 0.15, 0.0), line);
                }
            }
            Block::Space => p.y -= 8.0,
        }
    }
    let Pages {
        mut pages,
        cur,
        images,
        mut shaper,
        ..
    } = p;
    pages.push(cur);
    let total = pages.len();
    let footers: Vec<Option<Line>> = (0..total)
        .map(|i| {
            let footer = doc
                .footer
                .replace("{page}", &(i + 1).to_string())
                .replace("{total}", &total.to_string());
            shaper
                .layout(&footer, Weight::Regular, 8.0, W - 2.0 * M)
                .into_iter()
                .next()
        })
        .collect();
    // JPEGs are embedded unchanged (DCTDecode), each once even if it is shown once only.
    let pdf_images: Vec<Option<krilla::image::Image>> = images
        .iter()
        .map(|img| krilla::image::Image::from_jpeg(img.jpeg.clone().into(), true).ok())
        .collect();

    let mut document = Document::new_with(SerializeSettings::default());
    document.set_metadata(
        krilla::metadata::Metadata::new()
            .title(doc.title.clone())
            .creator("FLOW".into()),
    );
    for (ops, footer) in pages.iter().zip(&footers) {
        let mut page = document.start_page_with(PageSettings::from_wh(W, H).ok_or("page size")?);
        let mut surface = page.surface();
        for op in ops {
            match op {
                Op::Text {
                    x,
                    y,
                    size,
                    gray,
                    line,
                } => draw_line(&mut surface, *x, *y, *size, *gray, line),
                Op::Image { img, x, y, w, h } => {
                    let (Some(Some(image)), Some(sz)) =
                        (pdf_images.get(*img), Size::from_wh(*w, *h))
                    else {
                        continue;
                    };
                    surface.push_transform(&Transform::from_translate(*x, H - *y - *h));
                    surface.draw_image(image.clone(), sz);
                    surface.pop();
                }
            }
        }
        if let Some(line) = footer {
            // Right-aligned at the page margin.
            draw_line(&mut surface, W - M - line.width, 30.0, 8.0, 0.5, line);
        }
        surface.finish();
        page.finish();
    }
    document
        .finish()
        .map(|pdf| (pdf, missing))
        .map_err(|e| format!("{e:?}"))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Font book with only the tiny test font (tests/fixtures/make_report_test_font.py), so the
    /// tests do not depend on the fonts installed on the machine.
    pub(crate) fn test_book() -> FontBook {
        let mut db = fontdb::Database::new();
        db.load_font_data(include_bytes!("../../tests/fixtures/report-test-font.ttf").to_vec());
        FontBook::new(db)
    }

    // `pdf_text`: decodes the text of a report PDF via the ToUnicode maps (shared with the
    // integration tests).
    include!("../../tests/support/pdf_text.rs");

    fn find(h: &[u8], n: &[u8]) -> Option<usize> {
        h.windows(n.len()).position(|w| w == n)
    }

    const CYRILLIC: &str = "Привет мир";
    const ARABIC: [&str; 2] = ["مرحبا", "بالعالم"];
    const DEVANAGARI: &str = "नमस्ते";
    const CJK: &str = "你好世界";
    const KOREAN: &str = "안녕하세요";

    fn doc() -> Doc {
        Doc {
            title: "Отчёт".into(),
            blocks: vec![
                Block::Title(format!("Report – {CYRILLIC}")),
                Block::Meta("Created · ΑΒΓ".into()),
                Block::Heading(format!("Tag: {CJK}")),
                Block::Item(format!("{} {}", ARABIC[0], ARABIC[1])),
                Block::Detail(DEVANAGARI.into()),
                Block::Bubble {
                    outgoing: true,
                    head: format!("{KOREAN} · 2026"),
                    text: format!("{CYRILLIC} {} {}", ARABIC[0], CJK),
                },
                Block::Item(CJK.repeat(60)),
                Block::Item(format!("{CYRILLIC} ").repeat(80)),
            ],
            footer: "Page {page} of {total}".into(),
            uncovered_note: String::new(),
        }
    }

    #[test]
    fn every_script_is_embedded_and_round_trips() {
        let pdf = render(&doc(), &mut test_book(), Cjk::Sc).expect("pdf");
        assert!(pdf.starts_with(b"%PDF-"));
        assert!(find(&pdf[pdf.len() - 16..], b"%%EOF").is_some());
        for key in [
            &b"/CIDFontType2"[..],
            b"/Identity-H",
            b"/ToUnicode",
            b"/FontFile2",
        ] {
            assert!(
                find(&pdf, key).is_some(),
                "{}",
                String::from_utf8_lossy(key)
            );
        }
        // Subset font name: six capital letters and `+` (ISO 32000 9.6.4).
        let mut base = find(&pdf, b"/BaseFont").expect("BaseFont") + 9;
        while matches!(pdf[base], b' ' | b'/') {
            base += 1;
        }
        assert!(pdf[base..base + 6].iter().all(u8::is_ascii_uppercase));
        assert_eq!(pdf[base + 6], b'+');
        // The subset is much smaller than the font.
        assert!(pdf.len() < include_bytes!("../../tests/fixtures/report-test-font.ttf").len() * 2);

        // Runs of one line may be separate text objects: compare without whitespace.
        let text = pdf_text(&pdf);
        let squeeze = |s: &str| s.split_whitespace().collect::<String>();
        let flat = squeeze(&text);
        for want in [
            CYRILLIC,
            ARABIC[0],
            ARABIC[1],
            DEVANAGARI,
            CJK,
            KOREAN,
            "ΑΒΓ",
            "Page 1 of",
        ] {
            assert!(flat.contains(&squeeze(want)), "{want:?} missing in {text}");
        }
        assert!(!text.contains('\u{fffd}'), "{text}");
    }

    #[test]
    fn lines_wrap_on_shaped_widths_and_rtl_runs_are_reordered() {
        let mut book = test_book();
        let base = book.base(Weight::Regular).expect("base");
        let face = book.load(base).expect("face");
        let mut sh = Shaper {
            book: &mut book,
            base: [(base, face.clone()), (base, face)],
            cjk: Cjk::Sc,
        };
        // CJK has no spaces: breaks between ideographs; every line fits.
        let lines = sh.layout(&CJK.repeat(60), Weight::Regular, 10.0, 200.0);
        assert!(lines.len() > 5);
        assert!(lines.iter().all(|l| l.width <= 200.0 + 0.01));
        // Latin – Arabic – Latin in an LTR paragraph: the Arabic run sits in the middle with its
        // clusters in visual (descending) order.
        let text = format!("abc {} def", ARABIC[0]);
        let lines = sh.layout(&text, Weight::Regular, 10.0, 400.0);
        assert_eq!(lines.len(), 1);
        assert!(!lines[0].rtl);
        let starts: Vec<usize> = lines[0]
            .runs
            .iter()
            .flat_map(|r| r.glyphs.iter().map(|g| g.text_range.start))
            .collect();
        let arabic: Vec<usize> = starts
            .iter()
            .copied()
            .filter(|s| (4..4 + ARABIC[0].len()).contains(s))
            .collect();
        assert_eq!(arabic.len(), ARABIC[0].chars().count());
        assert!(arabic.windows(2).all(|w| w[0] > w[1]), "{arabic:?}");
        assert_eq!(starts.first(), Some(&0));
        assert_eq!(starts.last(), Some(&(text.len() - 1)));
        // An Arabic paragraph is right-to-left (right-aligned by `emit`).
        let lines = sh.layout(
            &format!("{} {}", ARABIC[0], ARABIC[1]),
            Weight::Regular,
            10.0,
            400.0,
        );
        assert!(lines[0].rtl);
    }

    /// An ISO time inserted into an Arabic sentence (isolated by `Options::tr`) stays one
    /// left-to-right unit, and the isolates get no glyph (nor a place in the text layer).
    #[test]
    fn isolated_values_stay_in_order_in_rtl_lines() {
        let mut book = test_book();
        let base = book.base(Weight::Regular).expect("base");
        let face = book.load(base).expect("face");
        let mut sh = Shaper {
            book: &mut book,
            base: [(base, face.clone()), (base, face)],
            cjk: Cjk::Sc,
        };
        let when = "2026-11-26T20:53:44Z";
        let text = format!("{} \u{2068}{when}\u{2069} · examiner", ARABIC[0]);
        let lines = sh.layout(&text, Weight::Regular, 10.0, 500.0);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].rtl);
        let starts: Vec<usize> = lines[0]
            .runs
            .iter()
            .flat_map(|r| r.glyphs.iter().map(|g| g.text_range.start))
            .collect();
        let at = text.find(when).expect("value");
        let isolates = [at - '\u{2068}'.len_utf8(), at + when.len()];
        assert!(starts.iter().all(|s| !isolates.contains(s)), "{starts:?}");
        let value: Vec<usize> = starts
            .iter()
            .copied()
            .filter(|s| (at..at + when.len()).contains(s))
            .collect();
        assert_eq!(value.len(), when.len());
        assert!(value.windows(2).all(|w| w[0] < w[1]), "{value:?}");
    }

    /// Han characters take the CJK font of the report language (Japanese vs. Korean forms).
    #[test]
    fn report_language_picks_the_cjk_font() {
        let mut db = fontdb::Database::new();
        db.load_font_data(include_bytes!("../../tests/fixtures/report-test-font.ttf").to_vec());
        db.load_font_data(
            include_bytes!("../../tests/fixtures/report-test-font-cjk-ja.ttf").to_vec(),
        );
        db.load_font_data(
            include_bytes!("../../tests/fixtures/report-test-font-cjk-ko.ttf").to_vec(),
        );
        let mut book = FontBook::new(db);
        let family = |book: &mut FontBook, c: char, cjk: Cjk| {
            let id = book.face_for(c, Weight::Regular, cjk).expect("face");
            book.db.face(id).expect("info").families[0].0.clone()
        };
        assert_eq!(
            family(&mut book, '日', Cjk::from_lang(Some("ja"))),
            "Yu Gothic"
        );
        assert_eq!(
            family(&mut book, '日', Cjk::from_lang(Some("ko"))),
            "Malgun Gothic"
        );
        // Not CJK: the locale does not matter.
        assert_eq!(family(&mut book, 'A', Cjk::Kr), "FLOW Report Test");
        assert_eq!(Cjk::from_lang(Some("zh-Hant")), Cjk::Tc);
        assert_eq!(Cjk::from_lang(Some("de")), Cjk::Sc);
        assert_eq!(Cjk::from_lang(None), Cjk::Sc);
        // And in a rendered PDF: the subset of the Japanese font is embedded.
        let pdf = render(&doc(), &mut book, Cjk::Jp).expect("pdf");
        assert!(find(&pdf, b"FLOWTestYuGothic").is_some());
        assert!(find(&pdf, b"FLOWTestMalgunGothic").is_none());
    }

    #[test]
    fn without_fonts_render_reports_an_error() {
        let mut empty = FontBook::new(fontdb::Database::new());
        assert!(render(&doc(), &mut empty, Cjk::Sc).is_err());
        // The Helvetica fallback still yields a report (Latin-1 only, other scripts as `?`).
        let pdf = super::super::to_pdf_helvetica(&doc(), None);
        let text = pdf_text(&pdf);
        assert!(text.contains("Page 1 of 1"), "{text}");
        assert!(text.contains("Tag: ????"), "{text}");
        // What it prints as `?` is counted like a character without a font.
        let missing = super::super::winansi_uncovered(&doc());
        assert!(missing.count > 20, "{missing:?}");
        assert_eq!(missing.chars[0], 'П');
    }

    /// Characters no installed font covers (here Thai and two Han characters the test font
    /// lacks): counted, named in a warning under the title, and each run of boxes keeps its
    /// characters in the text layer as one `ActualText` (all boxes share glyph id 0, whose
    /// ToUnicode entry can name only one character).
    #[test]
    fn uncovered_characters_are_counted_warned_and_keep_their_text() {
        let doc = Doc {
            title: "t".into(),
            blocks: vec![
                Block::Title("Report".into()),
                Block::Item("证据 file".into()),
                Block::Detail("ไทย · 证".into()),
            ],
            footer: "Page {page} of {total}".into(),
            uncovered_note: String::new(),
        };
        let (pdf, missing) = render_checked(&doc, &mut test_book(), Cjk::Sc).expect("pdf");
        assert_eq!(missing.count, 6, "{missing:?}");
        assert_eq!(missing.distinct, 5);
        assert_eq!(missing.chars, vec!['证', '据', 'ไ', 'ท', 'ย']);
        assert_eq!(
            missing.code_points(),
            "U+8BC1, U+636E, U+0E44, U+0E17, U+0E22"
        );
        let text = pdf_text(&pdf);
        assert!(
            text.contains("no installed font covers 6 characters of this report (U+8BC1, U+636E, U+0E44, U+0E17, U+0E22)"),
            "{text}"
        );
        // One ActualText per run of boxes, with exactly its characters.
        let actual = actual_texts(&pdf);
        for want in ["证据", "ไทย"] {
            assert!(
                actual.iter().any(|a| a == want),
                "{want:?} not in {actual:?}"
            );
        }
        // Without such characters: no warning.
        let (pdf, missing) = render_checked(&tests::doc(), &mut test_book(), Cjk::Sc).expect("pdf");
        assert_eq!(missing, Uncovered::default());
        assert!(!pdf_text(&pdf).contains("no installed font"));
        // A translated warning in a script without a font falls back to English.
        let doc = Doc {
            uncovered_note: "ไทย {n} {chars}".into(),
            ..doc_with(vec![Block::Title("x".into()), Block::Item("证".into())])
        };
        let (pdf, _) = render_checked(&doc, &mut test_book(), Cjk::Sc).expect("pdf");
        assert!(pdf_text(&pdf).contains("Warning: no installed font covers 1 characters"));
    }

    fn doc_with(blocks: Vec<Block>) -> Doc {
        Doc {
            title: "t".into(),
            blocks,
            footer: String::new(),
            uncovered_note: String::new(),
        }
    }

    /// The `/ActualText` strings of a PDF (UTF-16BE with BOM, literal or hex), decoded; content
    /// streams inflated where compressed.
    fn actual_texts(pdf: &[u8]) -> Vec<String> {
        use std::io::Read;
        let mut hay = pdf.to_vec();
        // Content streams may be Flate-compressed: inflate every stream that decodes.
        let mut i = 0;
        while let Some(at) = find(&pdf[i..], b"stream") {
            let start = i + at + 6;
            let start = start + usize::from(pdf.get(start) == Some(&b'\r')) + 1;
            let Some(len) = find(&pdf[start..], b"endstream") else {
                break;
            };
            let mut out = vec![];
            // Whatever inflates (also before an error at the end of the data) is searched.
            let _ = flate2::read::ZlibDecoder::new(&pdf[start..start + len]).read_to_end(&mut out);
            hay.extend_from_slice(&out);
            i = start + len + 9;
        }
        let mut found = vec![];
        let mut i = 0;
        while let Some(at) = find(&hay[i..], b"/ActualText") {
            let mut j = i + at + 11;
            while hay[j] == b' ' {
                j += 1;
            }
            let bytes: Vec<u8> = if hay[j] == b'<' {
                let end = j + find(&hay[j..], b">").expect("hex end");
                let hex: Vec<u8> = hay[j + 1..end]
                    .iter()
                    .copied()
                    .filter(u8::is_ascii_hexdigit)
                    .collect();
                hex.chunks(2)
                    .map(|h| {
                        u8::from_str_radix(std::str::from_utf8(h).expect("ascii"), 16).expect("hex")
                    })
                    .collect()
            } else {
                let mut out = vec![];
                let mut k = j + 1;
                while hay[k] != b')' {
                    if hay[k] == b'\\' {
                        k += 1;
                    }
                    out.push(hay[k]);
                    k += 1;
                }
                out
            };
            let units: Vec<u16> = bytes
                .chunks(2)
                .skip(1)
                .map(|c| u16::from_be_bytes([c[0], c[1]]))
                .collect();
            found.push(String::from_utf16_lossy(&units));
            i = j;
        }
        found
    }
}
