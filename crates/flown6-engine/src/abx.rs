//! Android Binary XML (ABX, ADR 0058): since Android 12 the system stores many XML files
//! (`packages.xml`, `users/0.xml`, `install_sessions.xml`, `runtime-permissions.xml` …) in binary.
//! This module converts ABX into equivalent text XML; after that the normal XML reader applies.
//!
//! Format according to the public AOSP source (`BinaryXmlSerializer`/`BinaryXmlPullParser`):
//! magic `ABX\0`, then tokens. A token byte carries the kind in the lower nibble (as in
//! XmlPullParser: START_DOCUMENT 0, END_DOCUMENT 1, START_TAG 2, END_TAG 3, TEXT 4, CDSECT 5,
//! ENTITY_REF 6, IGNORABLE_WHITESPACE 7, PROCESSING_INSTRUCTION 8, COMMENT 9, DOCDECL 10, ATTRIBUTE
//! 15) and the data type in the upper one (NULL, STRING, STRING_INTERNED, BYTES_HEX, BYTES_BASE64, INT,
//! INT_HEX, LONG, LONG_HEX, FLOAT, DOUBLE, BOOLEAN_TRUE, BOOLEAN_FALSE). Numbers big-endian; texts as
//! u16 length plus (modified) UTF-8; interned names as u16 index into a running table,
//! 0xFFFF = a new entry follows.

const T_NULL: u8 = 1 << 4;
const T_STRING: u8 = 2 << 4;
const T_INTERNED: u8 = 3 << 4;
const T_BYTES_HEX: u8 = 4 << 4;
const T_BYTES_B64: u8 = 5 << 4;
const T_INT: u8 = 6 << 4;
const T_INT_HEX: u8 = 7 << 4;
const T_LONG: u8 = 8 << 4;
const T_LONG_HEX: u8 = 9 << 4;
const T_FLOAT: u8 = 10 << 4;
const T_DOUBLE: u8 = 11 << 4;
const T_TRUE: u8 = 12 << 4;
const T_FALSE: u8 = 13 << 4;

const MAX_DEPTH: usize = 512;

struct Rd<'a> {
    b: &'a [u8],
    p: usize,
    interned: Vec<String>,
}

impl Rd<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8], String> {
        let s = self
            .b
            .get(self.p..self.p + n)
            .ok_or_else(|| format!("ABX truncated at byte {}", self.p))?;
        self.p += n;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16, String> {
        let s = self.take(2)?;
        Ok(u16::from_be_bytes([s[0], s[1]]))
    }
    fn i32(&mut self) -> Result<i32, String> {
        let s = self.take(4)?;
        Ok(i32::from_be_bytes([s[0], s[1], s[2], s[3]]))
    }
    fn i64(&mut self) -> Result<i64, String> {
        let s = self.take(8)?;
        Ok(i64::from_be_bytes(s.try_into().map_err(|_| "ABX: long")?))
    }
    fn utf(&mut self) -> Result<String, String> {
        let n = usize::from(self.u16()?);
        Ok(modified_utf8(self.take(n)?))
    }
    fn interned(&mut self) -> Result<String, String> {
        let i = self.u16()?;
        if i == 0xFFFF {
            let s = self.utf()?;
            self.interned.push(s.clone());
            Ok(s)
        } else {
            self.interned
                .get(usize::from(i))
                .cloned()
                .ok_or_else(|| format!("ABX: unknown interned name {i}"))
        }
    }
    fn bytes(&mut self) -> Result<Vec<u8>, String> {
        let n = usize::from(self.u16()?);
        Ok(self.take(n)?.to_vec())
    }
    /// Value of an attribute or text by data type.
    fn value(&mut self, ty: u8) -> Result<Option<String>, String> {
        Ok(Some(match ty {
            T_NULL => return Ok(None),
            T_STRING => self.utf()?,
            T_INTERNED => self.interned()?,
            T_BYTES_HEX => crate::bytes::hex_upper(&self.bytes()?),
            T_BYTES_B64 => base64(&self.bytes()?),
            T_INT => self.i32()?.to_string(),
            T_INT_HEX => format!("{:x}", self.i32()?),
            T_LONG => self.i64()?.to_string(),
            T_LONG_HEX => format!("{:x}", self.i64()?),
            T_FLOAT => f32::from_bits(self.i32()? as u32).to_string(),
            T_DOUBLE => f64::from_bits(self.i64()? as u64).to_string(),
            T_TRUE => "true".into(),
            T_FALSE => "false".into(),
            other => return Err(format!("ABX: unknown data type 0x{other:02x}")),
        }))
    }
}

/// Java's "modified UTF-8" (NUL as C0 80, surrogate pairs as 3 bytes each) to Rust text.
fn modified_utf8(b: &[u8]) -> String {
    match std::str::from_utf8(b) {
        Ok(s) => s.to_string(),
        Err(_) => {
            // Read as CESU-8: 3-byte sequences to UTF-16 units, then combine.
            let mut units: Vec<u16> = Vec::with_capacity(b.len());
            let mut i = 0;
            while i < b.len() {
                let c = b[i];
                if c < 0x80 {
                    units.push(u16::from(c));
                    i += 1;
                } else if c & 0xE0 == 0xC0 && i + 1 < b.len() {
                    units.push((u16::from(c & 0x1F) << 6) | u16::from(b[i + 1] & 0x3F));
                    i += 2;
                } else if c & 0xF0 == 0xE0 && i + 2 < b.len() {
                    units.push(
                        (u16::from(c & 0x0F) << 12)
                            | (u16::from(b[i + 1] & 0x3F) << 6)
                            | u16::from(b[i + 2] & 0x3F),
                    );
                    i += 3;
                } else {
                    units.push(0xFFFD);
                    i += 1;
                }
            }
            String::from_utf16_lossy(&units)
        }
    }
}

fn base64(b: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(b)
}

fn esc(s: &str, attr: bool) -> String {
    let mut o = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' if attr => o.push_str("&quot;"),
            c if (c as u32) < 0x20 && !matches!(c, '\t' | '\n' | '\r') => {
                o.push_str(&format!("&#x{:x};", c as u32));
            }
            c => o.push(c),
        }
    }
    o
}

/// Upper limit of the generated XML output.
const MAX_OUT: usize = 256 << 20;

/// ABX to text XML (UTF-8).
pub fn to_xml(data: &[u8]) -> Result<Vec<u8>, String> {
    if !data.starts_with(b"ABX\0") {
        return Err("no ABX magic".into());
    }
    let mut r = Rd {
        b: data,
        p: 4,
        interned: Vec::new(),
    };
    let mut out = String::from("<?xml version='1.0' encoding='UTF-8' standalone='yes' ?>\n");
    let mut open_tag = false;
    let mut depth = 0usize;
    while r.p < data.len() {
        // Interned names are 2-byte references to up to 64 KiB of text: without a limit a few
        // MiB of input turn into a multiple of output.
        if out.len() > MAX_OUT {
            return Err(format!("ABX: output over {MAX_OUT} bytes"));
        }
        let t = r.u8()?;
        let (cmd, ty) = (t & 0x0F, t & 0xF0);
        if cmd != 15 && open_tag {
            out.push('>');
            open_tag = false;
        }
        match cmd {
            0 | 1 => {
                r.value(ty)?;
            }
            2 => {
                let name = r.interned()?;
                depth += 1;
                if depth > MAX_DEPTH {
                    return Err("ABX: nested too deeply".into());
                }
                out.push('<');
                out.push_str(&name);
                open_tag = true;
            }
            3 => {
                let name = r.interned()?;
                depth = depth.saturating_sub(1);
                out.push_str("</");
                out.push_str(&name);
                out.push('>');
            }
            15 => {
                let name = r.interned()?;
                let v = r.value(ty)?.unwrap_or_default();
                if !open_tag {
                    return Err("ABX: attribute outside a start tag".into());
                }
                out.push(' ');
                out.push_str(&name);
                out.push_str("=\"");
                out.push_str(&esc(&v, true));
                out.push('"');
            }
            4 | 7 => {
                if let Some(v) = r.value(ty)? {
                    out.push_str(&esc(&v, false));
                }
            }
            5 => {
                if let Some(v) = r.value(ty)? {
                    out.push_str("<![CDATA[");
                    out.push_str(&v.replace("]]>", "]]]]><![CDATA[>"));
                    out.push_str("]]>");
                }
            }
            6 => {
                if let Some(v) = r.value(ty)? {
                    out.push('&');
                    out.push_str(&v);
                    out.push(';');
                }
            }
            8..=10 => {
                // Processing instruction, comment, DOCTYPE: irrelevant for the evaluation.
                r.value(ty)?;
            }
            other => return Err(format!("ABX: unknown token {other}")),
        }
    }
    Ok(out.into_bytes())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    /// Small ABX writer for tests.
    struct W(Vec<u8>, Vec<String>);
    impl W {
        fn utf(&mut self, s: &str) {
            self.0.extend_from_slice(&(s.len() as u16).to_be_bytes());
            self.0.extend_from_slice(s.as_bytes());
        }
        fn interned(&mut self, s: &str) {
            if let Some(i) = self.1.iter().position(|x| x == s) {
                self.0.extend_from_slice(&(i as u16).to_be_bytes());
            } else {
                self.0.extend_from_slice(&0xFFFFu16.to_be_bytes());
                self.utf(s);
                self.1.push(s.into());
            }
        }
        fn start(&mut self, n: &str) {
            self.0.push(2 | T_INTERNED);
            self.interned(n);
        }
        fn end(&mut self, n: &str) {
            self.0.push(3 | T_INTERNED);
            self.interned(n);
        }
        fn attr_str(&mut self, n: &str, v: &str) {
            self.0.push(15 | T_STRING);
            self.interned(n);
            self.utf(v);
        }
        fn attr_int(&mut self, n: &str, v: i32) {
            self.0.push(15 | T_INT);
            self.interned(n);
            self.0.extend_from_slice(&v.to_be_bytes());
        }
        fn attr_long_hex(&mut self, n: &str, v: i64) {
            self.0.push(15 | T_LONG_HEX);
            self.interned(n);
            self.0.extend_from_slice(&v.to_be_bytes());
        }
        fn attr_bool(&mut self, n: &str, v: bool) {
            self.0.push(15 | if v { T_TRUE } else { T_FALSE });
            self.interned(n);
        }
    }

    #[test]
    fn packages_like_document() {
        let mut w = W(b"ABX\0".to_vec(), Vec::new());
        w.0.push(T_NULL); // START_DOCUMENT
        w.start("packages");
        w.start("package");
        w.attr_str("name", "org.example.kite");
        w.attr_int("version", 42);
        w.attr_long_hex("ft", 0x18f3a2b4c00);
        w.attr_bool("isOrphaned", true);
        w.end("package");
        w.start("package");
        w.attr_str("name", "org.example.<lantern>");
        w.end("package");
        w.end("packages");
        w.0.push(1 | T_NULL); // END_DOCUMENT
        let xml = String::from_utf8(to_xml(&w.0).unwrap()).unwrap();
        assert!(xml.contains(r#"<package name="org.example.kite" version="42" ft="18f3a2b4c00" isOrphaned="true"></package>"#), "{xml}");
        assert!(xml.contains("org.example.&lt;lantern&gt;"));
        let v = crate::extract::xml::parse_xml(&w.0).unwrap();
        let text = format!("{v:?}");
        assert!(text.contains("org.example.kite"), "{text}");
    }

    #[test]
    fn truncated_is_error() {
        assert!(to_xml(b"ABX\0\x22\xff\xff\x00\x10ab").is_err());
        // Amplification: a 64 KiB name, then many 3-byte references to it → bounded.
        let mut w = W(b"ABX\0".to_vec(), Vec::new());
        w.start(&"n".repeat(65_000));
        for _ in 0..2_000_000 {
            w.0.extend_from_slice(&[3 | T_INTERNED, 0, 0]);
        }
        assert!(to_xml(&w.0).is_err());
        let mut w = W(b"ABX\0".to_vec(), Vec::new());
        w.0.push(T_NULL);
        w.start("a");
        w.attr_str("k", "v");
        w.attr_int("i", -1);
        w.end("a");
        for m in crate::value::corrupt_variants(&w.0, 3000) {
            let _ = to_xml(&m);
        }
        assert_eq!(base64(b"Man"), "TWFu");
        assert_eq!(base64(b"Ma"), "TWE=");
    }
}
