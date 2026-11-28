//! Parser for the LVM2 configuration format of the metadata: `name = value`, sections
//! `name { … }`, arrays `[a, b]`, strings in `"…"` (with `\` escapes), integers,
//! comments from `#`. Depth and number of nodes are limited.

/// A value of the metadata.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Value {
    Str(String),
    Int(i64),
    /// Number with decimals or otherwise not an integer – as text.
    Other(String),
    Arr(Vec<Value>),
    Sect(Section),
}

/// A section: entries in file order.
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct Section(pub Vec<(String, Value)>);

impl Section {
    pub(crate) fn get(&self, key: &str) -> Option<&Value> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }
    pub(crate) fn sect(&self, key: &str) -> Option<&Section> {
        match self.get(key)? {
            Value::Sect(s) => Some(s),
            _ => None,
        }
    }
    pub(crate) fn str(&self, key: &str) -> Option<&str> {
        match self.get(key)? {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }
    pub(crate) fn int(&self, key: &str) -> Option<i64> {
        match self.get(key)? {
            Value::Int(i) => Some(*i),
            _ => None,
        }
    }
    /// Non-negative number.
    pub(crate) fn u64(&self, key: &str) -> Option<u64> {
        u64::try_from(self.int(key)?).ok()
    }
    pub(crate) fn arr(&self, key: &str) -> Option<&[Value]> {
        match self.get(key)? {
            Value::Arr(a) => Some(a),
            _ => None,
        }
    }
    /// Subsections (e.g. all LVs in `logical_volumes`).
    pub(crate) fn sections(&self) -> impl Iterator<Item = (&str, &Section)> {
        self.0.iter().filter_map(|(k, v)| match v {
            Value::Sect(s) => Some((k.as_str(), s)),
            _ => None,
        })
    }
    /// Whether a string array (e.g. `status`) contains `flag`.
    pub(crate) fn has_flag(&self, key: &str, flag: &str) -> bool {
        self.arr(key)
            .is_some_and(|a| a.iter().any(|v| matches!(v, Value::Str(s) if s == flag)))
    }
}

const MAX_DEPTH: usize = 32;
const MAX_NODES: usize = 1_000_000;

struct Parser<'a> {
    b: &'a [u8],
    pos: usize,
    nodes: usize,
}

/// Parses a metadata text. `None` on syntax errors or exceeded limits.
pub(crate) fn parse(text: &[u8]) -> Option<Section> {
    let mut p = Parser {
        b: text,
        pos: 0,
        nodes: 0,
    };
    let s = p.section(0, true)?;
    Some(s)
}

impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.b.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(c) = self.peek() {
            if c == b'#' {
                while let Some(c) = self.peek() {
                    if c == b'\n' {
                        break;
                    }
                    self.pos += 1;
                }
            } else if c.is_ascii_whitespace() {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn ident(&mut self) -> Option<String> {
        let start = self.pos;
        while let Some(c) = self.peek() {
            if c.is_ascii_whitespace() || b"={}[],\"#".contains(&c) {
                break;
            }
            self.pos += 1;
        }
        if self.pos == start {
            return None;
        }
        Some(String::from_utf8_lossy(&self.b[start..self.pos]).into_owned())
    }

    /// Entries up to `}` (or up to end of text/NUL at the top level).
    fn section(&mut self, depth: usize, top: bool) -> Option<Section> {
        if depth > MAX_DEPTH {
            return None;
        }
        let mut out = Vec::new();
        loop {
            self.skip_ws();
            match self.peek() {
                None | Some(0) if top => return Some(Section(out)),
                None | Some(0) => return None,
                Some(b'}') if !top => {
                    self.pos += 1;
                    return Some(Section(out));
                }
                _ => {}
            }
            let key = self.ident()?;
            self.nodes += 1;
            if self.nodes > MAX_NODES {
                return None;
            }
            self.skip_ws();
            match self.peek()? {
                b'=' => {
                    self.pos += 1;
                    self.skip_ws();
                    let v = self.value(depth + 1)?;
                    out.push((key, v));
                }
                b'{' => {
                    self.pos += 1;
                    let s = self.section(depth + 1, false)?;
                    out.push((key, Value::Sect(s)));
                }
                _ => return None,
            }
        }
    }

    fn value(&mut self, depth: usize) -> Option<Value> {
        if depth > MAX_DEPTH {
            return None;
        }
        match self.peek()? {
            b'"' => self.string().map(Value::Str),
            b'[' => {
                self.pos += 1;
                let mut items = Vec::new();
                loop {
                    self.skip_ws();
                    match self.peek()? {
                        b']' => {
                            self.pos += 1;
                            return Some(Value::Arr(items));
                        }
                        b',' => self.pos += 1,
                        _ => {
                            self.nodes += 1;
                            if self.nodes > MAX_NODES {
                                return None;
                            }
                            items.push(self.value(depth + 1)?);
                        }
                    }
                }
            }
            _ => {
                let t = self.ident()?;
                Some(match t.parse::<i64>() {
                    Ok(i) => Value::Int(i),
                    Err(_) => Value::Other(t),
                })
            }
        }
    }

    fn string(&mut self) -> Option<String> {
        self.pos += 1; // "
        let mut out = Vec::new();
        loop {
            let c = self.peek()?;
            self.pos += 1;
            match c {
                b'"' => return Some(String::from_utf8_lossy(&out).into_owned()),
                b'\\' => {
                    out.push(self.peek()?);
                    self.pos += 1;
                }
                0 => return None,
                _ => out.push(c),
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn parses_metadata() {
        let t = b"vg0 {\nid = \"abc\"\nseqno = 7 # Kommentar\nstatus = [\"READ\", \"WRITE\"]\n\
            physical_volumes {\npv0 {\nid = \"x-y\"\npe_start = 2048\n}\n}\n}\n\
            # Generated\ncontents = \"Text \\\"Format\\\"\"\nversion = 1\nf = 1.5\n\0garbage";
        let s = parse(t).unwrap();
        let vg = s.sect("vg0").unwrap();
        assert_eq!(vg.int("seqno"), Some(7));
        assert!(vg.has_flag("status", "WRITE"));
        let pv = vg.sect("physical_volumes").unwrap().sect("pv0").unwrap();
        assert_eq!(pv.u64("pe_start"), Some(2048));
        assert_eq!(s.str("contents"), Some("Text \"Format\""));
        assert_eq!(s.get("f"), Some(&Value::Other("1.5".into())));
    }

    #[test]
    fn hostile_input() {
        assert!(parse(b"a { b { c ").is_none());
        assert!(parse(b"a = [1, 2").is_none());
        assert!(parse(b"a = \"x").is_none());
        let deep = "a{".repeat(1000);
        assert!(parse(deep.as_bytes()).is_none());
        let deep = format!("a = {}", "[".repeat(1000));
        assert!(parse(deep.as_bytes()).is_none());
        let mut seed = 7u32;
        for _ in 0..200 {
            let v: Vec<u8> = (0..300)
                .map(|_| {
                    seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                    b"ab =={}[]\",#\n1-"[(seed >> 16) as usize % 15]
                })
                .collect();
            let _ = parse(&v);
        }
    }
}
