// Text of a report PDF, for tests (ADR 0068). The report writer embeds font subsets with
// Identity-H encoding, so the text is not in the file as plain bytes: this decodes the content
// streams page by page through the ToUnicode CMap of the font selected with `Tf`, honours
// `/ActualText` spans and reverses `/ReversedChars` (RTL) runs back into logical order, as a PDF
// text extractor does. Fonts without ToUnicode (the Helvetica fallback) are read as Latin-1.
// Text objects (`BT … ET`) are separated by a line break.
//
// Not a general PDF parser: it reads what `report::to_pdf` writes (uncompressed object syntax,
// direct `/Length`, FlateDecode streams). Shared by the unit tests (`include!`) and the
// integration tests (`support::pdf_text`).

use std::collections::HashMap;
use std::io::Read as _;

struct PdfObj {
    dict: String,
    stream: Option<Vec<u8>>,
}

fn find_from(h: &[u8], n: &[u8], from: usize) -> Option<usize> {
    h.get(from..)?
        .windows(n.len())
        .position(|w| w == n)
        .map(|p| p + from)
}

/// Objects by number: dictionary text (Latin-1) and the decoded stream.
fn pdf_objects(pdf: &[u8]) -> HashMap<u32, PdfObj> {
    let mut out = HashMap::new();
    let mut i = 0;
    while let Some(p) = find_from(pdf, b" 0 obj", i) {
        i = p + 6;
        let num_start = pdf[..p]
            .iter()
            .rposition(|c| !c.is_ascii_digit())
            .map_or(0, |q| q + 1);
        let Some(num) = std::str::from_utf8(&pdf[num_start..p])
            .ok()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        let mut j = i;
        while j < pdf.len() && pdf[j].is_ascii_whitespace() {
            j += 1;
        }
        // Dictionary with nested << >>; other objects run to `endobj`.
        let dict_end = if pdf[j..].starts_with(b"<<") {
            let mut depth = 0;
            let mut k = j;
            while k + 1 < pdf.len() {
                if &pdf[k..k + 2] == b"<<" {
                    depth += 1;
                    k += 2;
                } else if &pdf[k..k + 2] == b">>" {
                    depth -= 1;
                    k += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    k += 1;
                }
            }
            k
        } else {
            find_from(pdf, b"endobj", j).unwrap_or(pdf.len())
        };
        let dict = String::from_utf8_lossy(&pdf[j..dict_end]).into_owned();
        let mut k = dict_end;
        while k < pdf.len() && pdf[k].is_ascii_whitespace() {
            k += 1;
        }
        let mut stream = None;
        if pdf[k..].starts_with(b"stream") {
            let mut s = k + 6;
            if pdf.get(s) == Some(&b'\r') {
                s += 1;
            }
            if pdf.get(s) == Some(&b'\n') {
                s += 1;
            }
            let len = dict_number(&dict, "/Length")
                .map(|n| n as usize)
                .or_else(|| find_from(pdf, b"endstream", s).map(|e| e - s))
                .unwrap_or(0);
            let raw = &pdf[s..(s + len).min(pdf.len())];
            stream = Some(if dict.contains("/FlateDecode") {
                let mut d = vec![];
                let _ = flate2::read::ZlibDecoder::new(raw).read_to_end(&mut d);
                d
            } else {
                raw.to_vec()
            });
            i = s + len;
        } else {
            i = dict_end;
        }
        out.insert(num, PdfObj { dict, stream });
    }
    out
}

/// Number after `key` (`/Length 12` or `/Length12`); not for indirect references.
fn dict_number(dict: &str, key: &str) -> Option<u32> {
    let mut from = 0;
    while let Some(p) = dict[from..].find(key) {
        let rest = &dict[from + p + key.len()..];
        from += p + key.len();
        // `/Length` must not match `/Length1`.
        if rest.starts_with(|c: char| c.is_ascii_alphabetic()) {
            continue;
        }
        let digits: String = rest
            .trim_start()
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        return digits.parse().ok();
    }
    None
}

/// Object number of the reference after `key` (`/ToUnicode 233 0 R`).
fn dict_ref(dict: &str, key: &str) -> Option<u32> {
    dict_number(dict, key)
}

/// ToUnicode CMap: code → text.
fn parse_cmap(data: &[u8]) -> HashMap<u32, String> {
    let text = String::from_utf8_lossy(data);
    let hex = |t: &str| u32::from_str_radix(t.trim_matches(|c| c == '<' || c == '>'), 16).ok();
    let utf16 = |t: &str| {
        let t = t.trim_matches(|c| c == '<' || c == '>');
        let units: Vec<u16> = (0..t.len() / 4)
            .filter_map(|k| u16::from_str_radix(&t[k * 4..k * 4 + 4], 16).ok())
            .collect();
        String::from_utf16_lossy(&units)
    };
    let mut map = HashMap::new();
    let mut mode = "";
    for line in text.lines() {
        let l = line.trim();
        if l.ends_with("beginbfchar") {
            mode = "char";
            continue;
        }
        if l.ends_with("beginbfrange") {
            mode = "range";
            continue;
        }
        if l.starts_with("end") {
            mode = "";
            continue;
        }
        let parts: Vec<&str> = l.split_whitespace().collect();
        match (mode, parts.as_slice()) {
            ("char", [code, uni]) => {
                if let Some(c) = hex(code) {
                    map.insert(c, utf16(uni));
                }
            }
            ("range", [a, b, uni]) if uni.starts_with('<') => {
                if let (Some(a), Some(b), Some(u)) = (hex(a), hex(b), hex(uni)) {
                    for (k, code) in (a..=b).enumerate() {
                        if let Some(ch) = char::from_u32(u + k as u32) {
                            map.insert(code, ch.to_string());
                        }
                    }
                }
            }
            _ => {}
        }
    }
    map
}

/// Unescaped bytes of a literal string starting after `(`; returns the index after `)`.
fn pdf_literal(s: &[u8], mut i: usize) -> (Vec<u8>, usize) {
    let mut out = vec![];
    let mut depth = 0;
    while i < s.len() {
        let c = s[i];
        i += 1;
        match c {
            b'\\' if i < s.len() => {
                let e = s[i];
                i += 1;
                match e {
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'b' => out.push(8),
                    b'f' => out.push(12),
                    b'0'..=b'7' => {
                        let mut v = (e - b'0') as u32;
                        for _ in 0..2 {
                            if matches!(s.get(i), Some(b'0'..=b'7')) {
                                v = v * 8 + (s[i] - b'0') as u32;
                                i += 1;
                            }
                        }
                        out.push(v as u8);
                    }
                    other => out.push(other),
                }
            }
            b'(' => {
                depth += 1;
                out.push(c);
            }
            b')' if depth == 0 => return (out, i),
            b')' => {
                depth -= 1;
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    (out, i)
}

fn hex_bytes(h: &[u8]) -> Vec<u8> {
    let digits: Vec<u8> = h.iter().copied().filter(u8::is_ascii_hexdigit).collect();
    digits
        .chunks(2)
        .filter_map(|c| {
            let s = std::str::from_utf8(c).ok()?;
            u8::from_str_radix(&format!("{s:0<2}"), 16).ok()
        })
        .collect()
}

/// Text of all pages, in page order.
pub fn pdf_text(pdf: &[u8]) -> String {
    let objs = pdf_objects(pdf);
    // Font object → ToUnicode map (None: simple font, bytes are Latin-1).
    let mut cmaps: HashMap<u32, Option<HashMap<u32, String>>> = HashMap::new();
    for (num, o) in &objs {
        if o.dict.contains("/Type/Font") || o.dict.contains("/Type /Font") {
            let cmap = dict_ref(&o.dict, "/ToUnicode")
                .and_then(|r| objs.get(&r))
                .and_then(|c| c.stream.as_deref())
                .map(parse_cmap);
            cmaps.insert(*num, cmap);
        }
    }
    let refs = |s: &str| -> Vec<u32> {
        let toks: Vec<&str> = s
            .split(|c: char| c.is_whitespace() || "[]<>/".contains(c))
            .filter(|t| !t.is_empty())
            .collect();
        toks.windows(3)
            .filter(|w| w[1] == "0" && w[2].starts_with('R'))
            .filter_map(|w| w[0].parse().ok())
            .collect()
    };
    // Pages in the order of the page tree.
    let mut pages: Vec<u32> = vec![];
    let root = objs
        .iter()
        .find(|(_, o)| o.dict.contains("/Type/Pages") || o.dict.contains("/Type /Pages"))
        .map(|(n, _)| *n);
    let mut stack: Vec<u32> = root.into_iter().collect();
    while let Some(n) = stack.pop() {
        let Some(o) = objs.get(&n) else { continue };
        if let Some(k) = o.dict.find("/Kids") {
            let end = o.dict[k..].find(']').map_or(o.dict.len(), |e| k + e);
            let kids = refs(&o.dict[k..end]);
            stack.extend(kids.into_iter().rev());
        } else {
            pages.push(n);
        }
    }
    let mut out = String::new();
    for page in pages {
        let Some(p) = objs.get(&page) else { continue };
        // Font resources: `/Resources N 0 R` or inline; `/Font<</f0 12 0 R …>>`.
        let res = match p.dict.find("/Resources") {
            Some(r) if !p.dict[r + 10..].trim_start().starts_with("<<") => {
                dict_ref(&p.dict, "/Resources")
                    .and_then(|n| objs.get(&n))
                    .map(|o| o.dict.clone())
                    .unwrap_or_default()
            }
            _ => p.dict.clone(),
        };
        let mut fonts: HashMap<String, u32> = HashMap::new();
        if let Some(f) = res.find("/Font") {
            let rest = &res[f + 5..];
            let start = rest.find("<<").map_or(0, |s| s + 2);
            let end = rest[start..].find(">>").map_or(rest.len(), |e| start + e);
            let body = &rest[start..end];
            for entry in body.split('/').skip(1) {
                let mut it = entry.split_whitespace();
                if let (Some(name), Some(num)) = (it.next(), it.next())
                    && let Ok(num) = num.parse()
                {
                    fonts.insert(name.to_string(), num);
                }
            }
        }
        let contents = match p.dict.find("/Contents") {
            Some(c) => {
                let rest = &p.dict[c + 9..];
                let end = if rest.trim_start().starts_with('[') {
                    rest.find(']').unwrap_or(rest.len())
                } else {
                    rest.find('R').map_or(rest.len(), |e| e + 1)
                };
                refs(&rest[..end])
            }
            None => vec![],
        };
        for c in contents {
            let Some(s) = objs.get(&c).and_then(|o| o.stream.as_deref()) else {
                continue;
            };
            decode_content(s, &fonts, &cmaps, &mut out);
        }
    }
    out
}

fn decode_content(
    s: &[u8],
    fonts: &HashMap<String, u32>,
    cmaps: &HashMap<u32, Option<HashMap<u32, String>>>,
    out: &mut String,
) {
    let mut font: Option<&Option<HashMap<u32, String>>> = None;
    let mut last_name = String::new();
    let mut reversed = false;
    let mut actual = false;
    let mut i = 0;
    let show = |bytes: &[u8], font: Option<&Option<HashMap<u32, String>>>, reversed: bool| {
        let mut parts: Vec<String> = match font {
            Some(Some(map)) => bytes
                .chunks(2)
                .filter(|c| c.len() == 2)
                .map(|c| {
                    let code = u16::from_be_bytes([c[0], c[1]]) as u32;
                    map.get(&code).cloned().unwrap_or_else(|| "\u{fffd}".into())
                })
                .collect(),
            _ => bytes.iter().map(|b| char::from(*b).to_string()).collect(),
        };
        if reversed {
            parts.reverse();
        }
        parts.concat()
    };
    while i < s.len() {
        let rest = &s[i..];
        if rest.starts_with(b"/ReversedChars") {
            reversed = true;
            i += 14;
        } else if rest.starts_with(b"/ActualText") {
            let mut j = i + 11;
            while j < s.len() && s[j].is_ascii_whitespace() {
                j += 1;
            }
            let bytes = if s.get(j) == Some(&b'(') {
                let (b, next) = pdf_literal(s, j + 1);
                j = next;
                b
            } else {
                let end = find_from(s, b">", j).unwrap_or(s.len());
                let b = hex_bytes(&s[j + 1..end]);
                j = end + 1;
                b
            };
            let units: Vec<u16> = bytes
                .chunks(2)
                .filter(|c| c.len() == 2)
                .map(|c| u16::from_be_bytes([c[0], c[1]]))
                .filter(|u| *u != 0xFEFF)
                .collect();
            out.push_str(&String::from_utf16_lossy(&units));
            actual = true;
            i = j;
        } else if rest.starts_with(b"EMC") {
            reversed = false;
            actual = false;
            i += 3;
        } else if rest.starts_with(b"ET") && !rest.get(2).is_some_and(u8::is_ascii_alphanumeric) {
            out.push('\n');
            i += 2;
        } else if rest.starts_with(b"Tf") {
            font = fonts.get(&last_name).and_then(|n| cmaps.get(n));
            i += 2;
        } else if s[i] == b'/' {
            let end = s[i + 1..]
                .iter()
                .position(|c| c.is_ascii_whitespace() || b"/[]()<>".contains(c))
                .map_or(s.len(), |e| i + 1 + e);
            last_name = String::from_utf8_lossy(&s[i + 1..end]).into_owned();
            i = end;
        } else if s[i] == b'(' {
            let (bytes, next) = pdf_literal(s, i + 1);
            i = next;
            if !actual {
                out.push_str(&show(&bytes, font, reversed));
            }
        } else if rest.starts_with(b"<<") {
            i += 2;
        } else if s[i] == b'<' {
            let end = find_from(s, b">", i).unwrap_or(s.len());
            let bytes = hex_bytes(&s[i + 1..end]);
            i = end + 1;
            if !actual {
                out.push_str(&show(&bytes, font, reversed));
            }
        } else {
            i += 1;
        }
    }
}
