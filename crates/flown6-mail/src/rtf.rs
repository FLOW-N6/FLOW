//! RTF bodies of Outlook messages: decompression of `PidTagRtfCompressed` (MS-OXRTFCP),
//! plain text from RTF, and the HTML encapsulated in RTF by Outlook (`\fromhtml1`, MS-OXRTFEX).
//!
//! The text conversion is deliberately small: it keeps the visible text, paragraphs, tabs and
//! Unicode/hex escapes and drops destinations (font table, pictures, objects …). It is not
//! a renderer.

use crate::mapi::decode;

const LZFU: u32 = 0x7546_5A4C; // "LZFu"
const MELA: u32 = 0x414C_454D; // "MELA" (stored uncompressed)
const MAX_RAW: usize = 64 << 20;

/// The dictionary preset of MS-OXRTFCP 2.1.2.1.
const PRESET: &[u8] = b"{\\rtf1\\ansi\\mac\\deff0\\deftab720{\\fonttbl;}{\\f0\\fnil \\froman \\fswiss \\fmodern \\fscript \\fdecor MS Sans SerifSymbolArialTimes New RomanCourier{\\colortbl\\red0\\green0\\blue0\r\n\\par \\pard\\plain\\f0\\fs20\\b\\i\\u\\tab\\tx";

/// Decompresses `PidTagRtfCompressed`.
pub fn decompress(data: &[u8]) -> Result<Vec<u8>, String> {
    if data.len() < 16 {
        return Err("RTF header too short".into());
    }
    let u32le = |o: usize| u32::from_le_bytes([data[o], data[o + 1], data[o + 2], data[o + 3]]);
    let comp_size = u32le(0) as usize;
    let raw_size = (u32le(4) as usize).min(MAX_RAW);
    let kind = u32le(8);
    let end = comp_size.saturating_add(4).min(data.len());
    let body = &data[16.min(end)..end];
    match kind {
        MELA => Ok(body[..raw_size.min(body.len())].to_vec()),
        LZFU => {
            let mut dict = [0u8; 4096];
            dict[..PRESET.len()].copy_from_slice(PRESET);
            let mut wp = PRESET.len();
            let mut out = Vec::with_capacity(raw_size);
            let mut i = 0;
            'outer: while i < body.len() {
                let control = body[i];
                i += 1;
                for bit in 0..8 {
                    if i >= body.len() || out.len() >= raw_size.max(1) && out.len() >= MAX_RAW {
                        break 'outer;
                    }
                    if control & (1 << bit) == 0 {
                        let b = body[i];
                        i += 1;
                        out.push(b);
                        dict[wp] = b;
                        wp = (wp + 1) % 4096;
                    } else {
                        if i + 1 >= body.len() {
                            break 'outer;
                        }
                        let word = u16::from_be_bytes([body[i], body[i + 1]]);
                        i += 2;
                        let offset = usize::from(word >> 4);
                        let len = usize::from(word & 0x0F) + 2;
                        if offset == wp {
                            break 'outer;
                        }
                        for k in 0..len {
                            let b = dict[(offset + k) % 4096];
                            out.push(b);
                            dict[wp] = b;
                            wp = (wp + 1) % 4096;
                        }
                    }
                }
            }
            out.truncate(raw_size);
            Ok(out)
        }
        other => Err(format!("unknown RTF compression 0x{other:08X}")),
    }
}

/// `\ansicpg<n>` of an RTF document.
pub fn code_page(rtf: &[u8]) -> Option<u32> {
    let head = &rtf[..rtf.len().min(512)];
    let pos = head.windows(8).position(|w| w == b"\\ansicpg")?;
    let digits: String = head[pos + 8..]
        .iter()
        .take_while(|b| b.is_ascii_digit())
        .map(|&b| char::from(b))
        .collect();
    digits.parse().ok()
}

/// Destinations whose content is not text.
const SKIP: &[&str] = &[
    "fonttbl",
    "colortbl",
    "stylesheet",
    "info",
    "pict",
    "object",
    "header",
    "footer",
    "headerl",
    "headerr",
    "footerl",
    "footerr",
    "themedata",
    "colorschememapping",
    "latentstyles",
    "datastore",
    "xmlnstbl",
    "listtable",
    "listoverridetable",
    "rsidtbl",
    "generator",
    "filetbl",
    "revtbl",
    "pgdsctbl",
    "mmathPr",
    "fldinst",
];

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Text,
    Html,
}

#[derive(Clone, Copy)]
struct State {
    skip: bool,
    /// Inside `{\*\htmltag …}`.
    htmltag: bool,
    /// Number of bytes/characters to skip after `\uN`.
    uc: usize,
}

/// Plain text of an RTF document (already decoded to a string in its code page).
pub fn to_text(rtf: &str) -> String {
    walk(rtf, Mode::Text)
}

/// The HTML encapsulated in an RTF body (`\fromhtml1`); `None` for ordinary RTF.
pub fn html_from_rtf(rtf: &str) -> Option<String> {
    // In the bytes: position 1024 may lie inside a character.
    let head = &rtf.as_bytes()[..rtf.len().min(1024)];
    if !head.windows(9).any(|w| w == b"\\fromhtml") {
        return None;
    }
    let html = walk(rtf, Mode::Html);
    (!html.trim().is_empty()).then_some(html)
}

fn walk(rtf: &str, mode: Mode) -> String {
    let cp = code_page(rtf.as_bytes()).unwrap_or(1252);
    let b = rtf.as_bytes();
    let mut out = String::with_capacity(rtf.len() / 2);
    let mut bytes: Vec<u8> = Vec::new(); // pending \'hh bytes
    let mut stack: Vec<State> = Vec::new();
    let mut st = State {
        skip: false,
        htmltag: false,
        uc: 1,
    };
    // \htmlrtf … \htmlrtf0: RTF-only content, not part of the HTML.
    let mut htmlrtf = false;
    let mut pending_skip = 0usize; // characters to skip after \uN
    let mut group_start = false; // right after '{'
    let mut high: Option<u32> = None; // first half of a surrogate pair (`\uN\uM`)
    let mut i = 0;

    let flush = |bytes: &mut Vec<u8>, out: &mut String| {
        if !bytes.is_empty() {
            out.push_str(&decode(bytes, Some(cp)));
            bytes.clear();
        }
    };
    let emit = |st: &State, htmlrtf: bool| -> bool {
        if st.skip {
            return false;
        }
        match mode {
            Mode::Text => !st.htmltag,
            Mode::Html => st.htmltag || !htmlrtf,
        }
    };

    while i < b.len() {
        let c = b[i];
        match c {
            b'{' => {
                flush(&mut bytes, &mut out);
                stack.push(st);
                group_start = true;
                i += 1;
                continue;
            }
            b'}' => {
                flush(&mut bytes, &mut out);
                if let Some(s) = stack.pop() {
                    st = s;
                }
                i += 1;
            }
            b'\\' => {
                i += 1;
                let Some(&n) = b.get(i) else { break };
                if n.is_ascii_alphabetic() {
                    let start = i;
                    while i < b.len() && b[i].is_ascii_alphabetic() {
                        i += 1;
                    }
                    let word = &rtf[start..i];
                    let pstart = i;
                    if i < b.len() && (b[i] == b'-' || b[i].is_ascii_digit()) {
                        i += 1;
                        while i < b.len() && b[i].is_ascii_digit() {
                            i += 1;
                        }
                    }
                    let param: Option<i64> = rtf[pstart..i].parse().ok();
                    if i < b.len() && b[i] == b' ' {
                        i += 1;
                    }
                    if group_start && SKIP.contains(&word) {
                        st.skip = true;
                    }
                    match word {
                        "htmltag" => st.htmltag = true,
                        "htmlrtf" => htmlrtf = param != Some(0),
                        "uc" => st.uc = param.unwrap_or(1).clamp(0, 8) as usize,
                        "u" => {
                            flush(&mut bytes, &mut out);
                            if let Some(v) = param {
                                let v = if v < 0 { v + 65536 } else { v };
                                // Characters beyond U+FFFF (emoji) come as two halves.
                                let v = match (u32::try_from(v).ok(), high.take()) {
                                    (Some(lo @ 0xDC00..=0xDFFF), Some(hi)) => {
                                        Some(0x1_0000 + ((hi - 0xD800) << 10) + (lo - 0xDC00))
                                    }
                                    (v, _) => v,
                                };
                                if let Some(hi @ 0xD800..=0xDBFF) = v {
                                    high = Some(hi);
                                } else if emit(&st, htmlrtf)
                                    && let Some(ch) = v.and_then(char::from_u32)
                                {
                                    out.push(ch);
                                }
                            }
                            pending_skip = st.uc;
                        }
                        "par" | "line" | "row" if emit(&st, htmlrtf) => {
                            flush(&mut bytes, &mut out);
                            if mode == Mode::Text || st.htmltag {
                                out.push('\n');
                            } else if !htmlrtf {
                                out.push_str("\r\n");
                            }
                        }
                        "tab" | "cell" if emit(&st, htmlrtf) => {
                            flush(&mut bytes, &mut out);
                            out.push('\t');
                        }
                        "emdash" if emit(&st, htmlrtf) => out.push('—'),
                        "endash" if emit(&st, htmlrtf) => out.push('–'),
                        "bullet" if emit(&st, htmlrtf) => out.push('•'),
                        "lquote" if emit(&st, htmlrtf) => out.push('‘'),
                        "rquote" if emit(&st, htmlrtf) => out.push('’'),
                        "ldblquote" if emit(&st, htmlrtf) => out.push('“'),
                        "rdblquote" if emit(&st, htmlrtf) => out.push('”'),
                        _ => {}
                    }
                    group_start = false;
                    continue;
                }
                // Control symbol.
                i = boundary(rtf, i + 1);
                match n {
                    b'\'' => {
                        let hex = rtf
                            .get(i..i + 2)
                            .and_then(|h| u8::from_str_radix(h, 16).ok());
                        i = boundary(rtf, i + 2);
                        if pending_skip > 0 {
                            pending_skip -= 1;
                        } else if let Some(h) = hex
                            && emit(&st, htmlrtf)
                        {
                            bytes.push(h);
                        }
                    }
                    b'*' => {
                        // `{\*\htmltag` is content in HTML mode; other `\*` destinations are not.
                        let is_htmltag = rtf[i..].trim_start().starts_with("\\htmltag");
                        if group_start && !(is_htmltag && mode == Mode::Html) {
                            st.skip = true;
                        }
                        if is_htmltag {
                            st.htmltag = true;
                        }
                        continue;
                    }
                    b'\\' | b'{' | b'}' if emit(&st, htmlrtf) => {
                        flush(&mut bytes, &mut out);
                        out.push(char::from(n));
                    }
                    b'~' if emit(&st, htmlrtf) => out.push('\u{a0}'),
                    b'_' if emit(&st, htmlrtf) => out.push('-'),
                    b'\n' | b'\r' if emit(&st, htmlrtf) && mode == Mode::Text => out.push('\n'),
                    _ => {}
                }
            }
            b'\r' | b'\n' => i += 1,
            _ => {
                if pending_skip > 0 {
                    pending_skip -= 1;
                    i = boundary(rtf, i + 1);
                    group_start = false;
                    continue;
                }
                let next = rtf[i..]
                    .find(['\\', '{', '}', '\r', '\n'])
                    .map_or(b.len(), |p| i + p);
                if emit(&st, htmlrtf) {
                    flush(&mut bytes, &mut out);
                    out.push_str(&rtf[i..next]);
                    high = None;
                }
                i = next;
            }
        }
        group_start = false;
    }
    flush(&mut bytes, &mut out);
    match mode {
        Mode::Text => out
            .lines()
            .map(str::trim_end)
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_string(),
        Mode::Html => out,
    }
}

/// The next character boundary at or after `i` (malformed escapes must not split a character).
fn boundary(s: &str, mut i: usize) -> usize {
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i.min(s.len())
}

/// Compresses as "MELA" (uncompressed with header), for tests.
#[cfg(test)]
pub(crate) fn wrap_uncompressed(rtf: &[u8]) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(&((rtf.len() + 12) as u32).to_le_bytes());
    v.extend_from_slice(&(rtf.len() as u32).to_le_bytes());
    v.extend_from_slice(&MELA.to_le_bytes());
    v.extend_from_slice(&0u32.to_le_bytes());
    v.extend_from_slice(rtf);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The example of MS-OXRTFCP 3.1.1 (compressed RTF "{\rtf1\ansi\ansicpg1252\pard hello world}").
    #[test]
    fn lzfu_example() {
        let comp: [u8; 59] = [
            0x2d, 0x00, 0x00, 0x00, 0x2b, 0x00, 0x00, 0x00, 0x4c, 0x5a, 0x46, 0x75, 0xf1, 0xc5,
            0xc7, 0xa7, 0x03, 0x00, 0x0a, 0x00, 0x72, 0x63, 0x70, 0x67, 0x31, 0x32, 0x35, 0x42,
            0x32, 0x0a, 0xf3, 0x20, 0x68, 0x65, 0x6c, 0x09, 0x00, 0x20, 0x62, 0x77, 0x05, 0xb0,
            0x6c, 0x64, 0x7d, 0x0a, 0x80, 0x0f, 0xa0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00,
        ];
        let raw = decompress(&comp).expect("decompress");
        assert_eq!(
            String::from_utf8_lossy(&raw),
            "{\\rtf1\\ansi\\ansicpg1252\\pard hello world}\r\n"
        );
        assert_eq!(code_page(&raw), Some(1252));
        assert_eq!(to_text(&String::from_utf8_lossy(&raw)), "hello world");
    }

    #[test]
    fn mela() {
        let raw = decompress(&wrap_uncompressed(b"{\\rtf1 x}")).expect("mela");
        assert_eq!(raw, b"{\\rtf1 x}");
    }

    #[test]
    fn text() {
        let rtf = "{\\rtf1\\ansi\\ansicpg1252{\\fonttbl{\\f0 Arial;}}{\\*\\generator x;}\\pard Gr\\'fc\\'dfe\\par \\u8364?uro\\tab x\\par}";
        assert_eq!(to_text(rtf), "Grüße\n€uro\tx");
    }

    /// Emoji are written as two halves, each with a fallback character.
    #[test]
    fn surrogate_pairs() {
        assert_eq!(to_text("{\\rtf1 a\\u-10179?\\u-8704?b}"), "a\u{1F600}b");
        // Halves without their partner: dropped, the text around them stays.
        assert_eq!(to_text("{\\rtf1 a\\u-10179?b\\u-8704?c\\u228?}"), "abcä");
    }

    /// Byte 1024 may lie inside a character.
    #[test]
    fn html_marker_in_multibyte_text() {
        let rtf = format!("{{\\rtf1 {}", "äü".repeat(600));
        assert_eq!(html_from_rtf(&rtf), None);
        assert_eq!(html_from_rtf(&format!("x{rtf}")), None);
    }

    #[test]
    fn encapsulated_html() {
        let rtf = "{\\rtf1\\ansi\\ansicpg1252\\fromhtml1 \\deff0{\\fonttbl{\\f0 Arial;}}\
{\\*\\htmltag19 <html>}{\\*\\htmltag50 <body>}\\htmlrtf {\\htmlrtf0 Hello \\'e4\
{\\*\\htmltag84 <br>}\\htmlrtf \\par\\htmlrtf0 world{\\*\\htmltag58 </body>}{\\*\\htmltag27 </html>}}}";
        let html = html_from_rtf(rtf).expect("html");
        assert!(
            html.contains("<html><body>Hello ä<br>world</body></html>"),
            "{html}"
        );
        assert!(html_from_rtf("{\\rtf1 plain}").is_none());
        let text = to_text(rtf);
        assert!(text.contains("Hello ä") && text.contains("world"), "{text}");
    }
}
