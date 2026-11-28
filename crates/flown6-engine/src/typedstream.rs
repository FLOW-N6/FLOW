//! Text from a `typedstream` archive (NSArchiver, `\x04\x0bstreamtyped…`), as messages on
//! iOS/macOS store it in `attributedBody` or `part_text`: an NSAttributedString whose text follows as
//! an NSString (or NSMutableString) with type `+` and a length prefix.
//!
//! Only this text is read, not the attributes (links, mentions, formatting).
//! Lengths: one byte (< 0x81), `0x81` + 2 bytes or `0x82` + 4 bytes, little endian.

const MAGIC: &[u8] = b"\x04\x0bstreamtyped";

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// The text of the first NSString in the archive; `None` if it is not a typedstream or holds no text.
pub fn text(b: &[u8]) -> Option<String> {
    if !b.starts_with(MAGIC) {
        return None;
    }
    let class = [&b"NSMutableString"[..], &b"NSString"[..]]
        .iter()
        .filter_map(|c| find(b, c))
        .min()?;
    // After the class name: type `+` (C string with length).
    let plus = class + find(&b[class..], b"\x01+")? + 2;
    let (len, at) = match *b.get(plus)? {
        0x81 => (
            usize::from(u16::from_le_bytes([*b.get(plus + 1)?, *b.get(plus + 2)?])),
            plus + 3,
        ),
        0x82 => (
            u32::from_le_bytes(b.get(plus + 1..plus + 5)?.try_into().ok()?) as usize,
            plus + 5,
        ),
        n if n < 0x80 => (usize::from(n), plus + 1),
        _ => return None,
    };
    let raw = b.get(at..at.checked_add(len)?)?;
    String::from_utf8(raw.to_vec()).ok()
}

/// Registers `typedstream_text(blob)` in a connection: the text of [`text`], NULL for anything
/// else (no typedstream, not a blob). For queries that fall back to `message.attributedBody`
/// when `message.text` is empty (iOS 16+ stores many iMessage texts only there).
pub fn register(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
    use rusqlite::functions::FunctionFlags;
    use rusqlite::types::ValueRef;
    conn.create_scalar_function(
        "typedstream_text",
        1,
        FunctionFlags::SQLITE_UTF8
            | FunctionFlags::SQLITE_DETERMINISTIC
            | FunctionFlags::SQLITE_INNOCUOUS,
        |ctx| {
            Ok(match ctx.get_raw(0) {
                ValueRef::Blob(b) => text(b),
                _ => None,
            })
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An archive as in `attributedBody`: header, class chain, text with length prefix, attributes.
    fn archive(t: &str, class: &str) -> Vec<u8> {
        let mut b = MAGIC.to_vec();
        b.extend(b"\x81\xe8\x03\x84\x01@\x84\x84\x84\x12NSAttributedString\x00\x84\x84\x08NSObject\x00\x85\x92\x84\x84\x84");
        b.push(class.len() as u8);
        b.extend(class.as_bytes());
        b.extend(b"\x01\x94\x84\x01+");
        let n = t.len();
        if n < 0x80 {
            b.push(n as u8);
        } else if n <= 0xffff {
            b.push(0x81);
            b.extend((n as u16).to_le_bytes());
        } else {
            b.push(0x82);
            b.extend((n as u32).to_le_bytes());
        }
        b.extend(t.as_bytes());
        b.extend(b"\x86\x84\x02iI\x01\x1e\x92\x84\x84\x84\x0cNSDictionary\x00");
        b
    }

    #[test]
    fn reads_text_of_all_length_forms() {
        assert_eq!(
            text(&archive("Hallo 👋", "NSString")).as_deref(),
            Some("Hallo 👋")
        );
        let long = "x".repeat(300);
        assert_eq!(text(&archive(&long, "NSMutableString")), Some(long));
        let huge = "y".repeat(70_000);
        assert_eq!(text(&archive(&huge, "NSString")), Some(huge));
    }

    #[test]
    fn rejects_other_data() {
        assert_eq!(text(b"bplist00"), None);
        assert_eq!(text(MAGIC), None);
        let mut cut = archive("abgeschnitten", "NSString");
        cut.truncate(cut.len() - 40);
        assert_eq!(text(&cut), None);
    }

    #[test]
    fn corrupt_archives_do_not_panic() {
        for m in crate::value::corrupt_variants(&archive("Hallo Welt", "NSString"), 3000) {
            let _ = text(&m);
        }
    }
}
