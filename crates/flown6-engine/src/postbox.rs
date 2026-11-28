//! Telegram postbox (iOS): make messages and objects from the key-value database
//! `telegram-data/account-*/postbox/db/db_sqlite` readable.
//!
//! The database consists of tables `t<n>` with `key` and `value`. The values are binary:
//!
//! - **Objects** (peers, media, message attributes): sequence of fields `key length (u8) ‖
//!   key ‖ type (u8) ‖ value`, numbers little-endian. Types: 0 Int32, 1 Int64, 2 Bool, 3 Double,
//!   4 String (length i32 + UTF-8), 5 object (type hash i32, length i32, fields), 6 Int32 list,
//!   7 Int64 list, 8 object list, 9 object dictionary, 10 bytes, 11 nil, 12 string list,
//!   13 bytes list. A root object is stored under the key `_`.
//! - **Messages** (message table, key = peer i64 ‖ namespace i32 ‖ time i32 ‖ ID i32,
//!   big-endian): entry type u8, stable ID u32, stable version u32, data flags u8 with optional
//!   fields, flags u32, tags u32, forward info (flags u8 and fields), author (u8 + i64), text
//!   (length i32 + UTF-8), attributes, embedded media (each length i32 + object), referenced
//!   media (namespace i32 + ID i64). Whatever follows is returned as `tail` (hex) in the result.
//!
//! For description files this is available as SQL functions in every extraction connection
//! ([`register`]): `postbox_json(value, 'message' | 'object')` returns JSON (for `json_extract`,
//! `decode: json`), `be_int(blob, start, length)` reads a big-endian integer from a blob
//! (start from 1 as with `substr`), e.g. for parts of a composite key.

use serde_json::{Map, Value, json};

/// Depth of nested objects beyond which the value counts as broken.
const MAX_DEPTH: usize = 32;
/// Bytes values up to this size come in full as hex; larger ones shortened.
const MAX_HEX: usize = 64 << 10;

struct Reader<'a> {
    b: &'a [u8],
    o: usize,
}

impl<'a> Reader<'a> {
    fn new(b: &'a [u8]) -> Self {
        Reader { b, o: 0 }
    }
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let end = self.o.checked_add(n)?;
        let s = self.b.get(self.o..end)?;
        self.o = end;
        Some(s)
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn i32(&mut self) -> Option<i32> {
        Some(i32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn i64(&mut self) -> Option<i64> {
        Some(i64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    fn f64(&mut self) -> Option<f64> {
        Some(f64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    /// Length (i32) followed by that many bytes.
    fn sized(&mut self) -> Option<&'a [u8]> {
        let n = usize::try_from(self.i32()?).ok()?;
        self.take(n)
    }
    /// Count (i32) of entries with at least `min` bytes; more than remain means broken.
    fn count(&mut self, min: usize) -> Option<usize> {
        let n = usize::try_from(self.i32()?).ok()?;
        (n.checked_mul(min.max(1))? <= self.b.len() - self.o).then_some(n)
    }
    fn done(&self) -> bool {
        self.o >= self.b.len()
    }
}

fn text(b: &[u8]) -> Value {
    Value::String(String::from_utf8_lossy(b).into_owned())
}

fn bytes(b: &[u8]) -> Value {
    let shown = &b[..b.len().min(MAX_HEX)];
    let mut m = Map::new();
    m.insert("len".into(), json!(b.len()));
    m.insert("hex".into(), json!(crate::bytes::hex(shown)));
    if shown.len() < b.len() {
        m.insert("hex_truncated".into(), json!(true));
    }
    Value::Object(m)
}

/// Fields of an object up to the end of `b`.
fn fields(b: &[u8], depth: usize) -> Option<Map<String, Value>> {
    if depth > MAX_DEPTH {
        return None;
    }
    let mut r = Reader::new(b);
    let mut out = Map::new();
    while !r.done() {
        let kl = usize::from(r.u8()?);
        let k = String::from_utf8_lossy(r.take(kl)?).into_owned();
        let t = r.u8()?;
        let v = value(&mut r, t, depth)?;
        out.insert(k, v);
    }
    Some(out)
}

/// An embedded object: type hash, length, fields. The type is stored as `_type` (u32).
fn object(r: &mut Reader<'_>, depth: usize) -> Option<Value> {
    let ty = r.u32()?;
    let body = r.sized()?;
    let mut m = fields(body, depth + 1)?;
    m.insert("_type".into(), json!(ty));
    Some(Value::Object(m))
}

fn value(r: &mut Reader<'_>, t: u8, depth: usize) -> Option<Value> {
    Some(match t {
        0 => json!(r.i32()?),
        1 => json!(r.i64()?),
        2 => json!(r.u8()? != 0),
        3 => {
            let f = r.f64()?;
            if f.is_finite() { json!(f) } else { Value::Null }
        }
        4 => text(r.sized()?),
        5 => object(r, depth)?,
        6 => {
            let n = r.count(4)?;
            Value::Array(
                (0..n)
                    .map(|_| r.i32().map(|v| json!(v)))
                    .collect::<Option<_>>()?,
            )
        }
        7 => {
            let n = r.count(8)?;
            Value::Array(
                (0..n)
                    .map(|_| r.i64().map(|v| json!(v)))
                    .collect::<Option<_>>()?,
            )
        }
        8 => {
            let n = r.count(8)?;
            Value::Array((0..n).map(|_| object(r, depth)).collect::<Option<_>>()?)
        }
        9 => {
            let n = r.count(16)?;
            Value::Array(
                (0..n)
                    .map(|_| Some(json!([object(r, depth)?, object(r, depth)?])))
                    .collect::<Option<_>>()?,
            )
        }
        10 => bytes(r.sized()?),
        11 => Value::Null,
        12 => {
            let n = r.count(4)?;
            Value::Array((0..n).map(|_| r.sized().map(text)).collect::<Option<_>>()?)
        }
        13 => {
            let n = r.count(4)?;
            Value::Array(
                (0..n)
                    .map(|_| r.sized().map(bytes))
                    .collect::<Option<_>>()?,
            )
        }
        _ => return None,
    })
}

/// An encoded object as JSON; the root object (key `_`) is returned directly.
pub fn decode_object(b: &[u8]) -> Option<Value> {
    let mut m = fields(b, 0)?;
    if m.len() == 1
        && let Some(Value::Object(_)) = m.get("_")
    {
        return m.remove("_");
    }
    Some(Value::Object(m))
}

/// A message entry of the message table as JSON; `None` if it does not parse cleanly.
pub fn decode_message(b: &[u8]) -> Option<Value> {
    let mut r = Reader::new(b);
    let mut m = Map::new();
    let entry = r.u8()?;
    if entry != 0 {
        // Other entry types (holes) carry no message.
        return None;
    }
    m.insert("stable_id".into(), json!(r.u32()?));
    m.insert("stable_version".into(), json!(r.u32()?));
    let df = r.u8()?;
    m.insert("data_flags".into(), json!(df));
    if df & 1 != 0 {
        m.insert("globally_unique_id".into(), json!(r.i64()?));
    }
    if df & 2 != 0 {
        m.insert("global_tags".into(), json!(r.u32()?));
    }
    if df & 4 != 0 {
        m.insert("grouping_key".into(), json!(r.i64()?));
    }
    if df & 8 != 0 {
        m.insert("group_info".into(), json!(r.u32()?));
    }
    if df & 16 != 0 {
        m.insert("local_tags".into(), json!(r.u32()?));
    }
    if df & 32 != 0 {
        m.insert("thread_id".into(), json!(r.i64()?));
    }
    let flags = r.u32()?;
    m.insert("flags".into(), json!(flags));
    m.insert("unsent".into(), json!(flags & 1 != 0));
    m.insert("failed".into(), json!(flags & 2 != 0));
    m.insert("incoming".into(), json!(flags & 4 != 0));
    m.insert("tags".into(), json!(r.u32()?));
    let ff = r.u8()?;
    if ff != 0 {
        let mut f = Map::new();
        f.insert("flags".into(), json!(ff));
        f.insert("author_id".into(), json!(r.i64()?));
        f.insert("date".into(), json!(r.i32()?));
        if ff & 2 != 0 {
            f.insert("source_id".into(), json!(r.i64()?));
        }
        if ff & 4 != 0 {
            f.insert(
                "source_message".into(),
                json!({ "peer_id": r.i64()?, "namespace": r.i32()?, "id": r.i32()? }),
            );
        }
        if ff & 8 != 0 {
            f.insert("author_signature".into(), text(r.sized()?));
        }
        if ff & 16 != 0 {
            f.insert("psa_type".into(), text(r.sized()?));
        }
        if ff & 32 != 0 {
            f.insert("info_flags".into(), json!(r.i32()?));
        }
        m.insert("forward".into(), Value::Object(f));
    }
    if r.u8()? != 0 {
        m.insert("author_id".into(), json!(r.i64()?));
    }
    m.insert("text".into(), text(r.sized()?));
    let n = r.count(4)?;
    let attrs = (0..n)
        .map(|_| decode_object(r.sized()?))
        .collect::<Option<Vec<_>>>()?;
    m.insert("attributes".into(), Value::Array(attrs));
    let n = r.count(4)?;
    let media = (0..n)
        .map(|_| decode_object(r.sized()?))
        .collect::<Option<Vec<_>>>()?;
    m.insert("media".into(), Value::Array(media));
    let n = r.count(12)?;
    let refs = (0..n)
        .map(|_| Some(json!({ "namespace": r.i32()?, "id": r.i64()? })))
        .collect::<Option<Vec<_>>>()?;
    m.insert("referenced_media".into(), Value::Array(refs));
    if !r.done() {
        m.insert("tail".into(), json!(crate::bytes::hex(&b[r.o..])));
    }
    Some(Value::Object(m))
}

/// Big-endian integer from `b[start-1 .. start-1+len]` (1 to 8 bytes); 8 bytes as i64, otherwise
/// unsigned.
pub fn be_int(b: &[u8], start: i64, len: i64) -> Option<i64> {
    let start = usize::try_from(start.checked_sub(1)?).ok()?;
    let len = usize::try_from(len).ok().filter(|l| (1..=8).contains(l))?;
    let s = b.get(start..start.checked_add(len)?)?;
    let mut v: u64 = 0;
    for x in s {
        v = (v << 8) | u64::from(*x);
    }
    Some(v as i64)
}

/// Text of a serialized Telegram message (TL, Android `cache4.db` `messages_v2.data`): in every
/// layer of `message#…` the text is the TL string right after the `date` field (`int`, Unix
/// seconds). The row's date column is known, so the field is found by its value instead of by
/// walking the optional fields before it, whose layout changes between layers. A hit counts only
/// if the string is complete and valid UTF-8; otherwise the next occurrence is tried. `None` for
/// service messages (no text) and when nothing fits.
pub fn tl_text(data: &[u8], date: i64) -> Option<String> {
    let date = i32::try_from(date).ok()?.to_le_bytes();
    // Constructor and flags come first; the date can only follow them.
    let mut from = 8usize;
    while from + 4 <= data.len() {
        let at = from + data.get(from..)?.windows(4).position(|w| w == date)?;
        let p = at + 4;
        if let Some(text) = tl_string(data, p) {
            return Some(text);
        }
        from = at + 1;
    }
    None
}

/// Sender (`from_id`) of a serialized Telegram message: the `Peer` that follows constructor,
/// flags (one or two words) and id. As dialog ids in `cache4.db`: user positive, group/channel
/// negative. `None` if no peer constructor is found there (service records, other layouts).
pub fn tl_from_id(data: &[u8]) -> Option<i64> {
    let u32_at = |o: usize| {
        data.get(o..o + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let i64_at = |o: usize| {
        data.get(o..o + 8)
            .map(|b| i64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
    };
    let i32_at = |o: usize| {
        data.get(o..o + 4)
            .map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as i64)
    };
    for off in [12usize, 16] {
        match u32_at(off)? {
            0x5951_1722 => return i64_at(off + 4), // peerUser user_id:long
            0xa2a5_371e | 0x36c6_019a => return i64_at(off + 4).map(|v| -v), // peerChannel / peerChat
            0x9db1_bc6d => return i32_at(off + 4), // peerUser user_id:int (old layers)
            0xbddd_e532 | 0xbad0_e5bb => return i32_at(off + 4).map(|v| -v),
            _ => {}
        }
    }
    None
}

/// Field of a serialized Telegram user (TL `user#…`, Android `cache4.db` `users.data`):
/// `name` (first and last name as written), `username` or `phone`. `users.name` only holds a
/// lower-case search form. The record is constructor, flags (one or two words), `id:long`, then
/// `access_hash` (flag 0), `first_name` (1), `last_name` (2), `username` (3), `phone` (4). The
/// row's uid is known, so the id is found by its value, which also tells one flags word from
/// two. `None` for other layouts (old layers with `id:int`, `userEmpty`) and absent fields.
pub fn tl_user(data: &[u8], uid: i64, field: &str) -> Option<String> {
    let id = uid.to_le_bytes();
    let at = [12usize, 8]
        .into_iter()
        .find(|&o| data.get(o..o + 8) == Some(&id[..]))?;
    let flags = u32::from_le_bytes(data.get(4..8)?.try_into().ok()?);
    let mut p = at + 8;
    if flags & 1 != 0 {
        p += 8;
    }
    let mut next = |bit: u32| -> Option<Option<String>> {
        if flags & (1 << bit) == 0 {
            return Some(None);
        }
        let (s, end) = tl_string_at(data, p)?;
        p = end;
        Some(Some(s))
    };
    let first = next(1)?;
    let last = next(2)?;
    let username = next(3)?;
    let phone = next(4)?;
    let filled = |s: Option<String>| s.filter(|s| !s.trim().is_empty());
    match field {
        "name" => {
            let name = [first, last]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" ");
            filled(Some(name.trim().to_string()))
        }
        "username" => filled(username),
        "phone" => filled(phone),
        _ => None,
    }
}

/// Title of a serialized Telegram group or channel (TL `chat#…`/`channel#…`/`…Forbidden`,
/// `chats.data`) as written; `chats.name` is its lower-case search form. The title is the TL
/// string after `id:long` – directly, or after `access_hash` (channels). The id is found by the
/// row's uid; of the two places the one whose lower-case form equals `search_name` wins, without
/// such a match the first that holds a string. `None` if the id is not found (old layers).
pub fn tl_chat_title(data: &[u8], uid: i64, search_name: Option<&str>) -> Option<String> {
    let id = uid.to_le_bytes();
    let at = [4usize, 8, 12]
        .into_iter()
        .find(|&o| data.get(o..o + 8) == Some(&id[..]))?;
    let found: Vec<String> = [at + 8, at + 16]
        .into_iter()
        .filter_map(|p| tl_string_at(data, p).map(|(s, _)| s))
        .filter(|s| !s.trim().is_empty() && !s.chars().any(char::is_control))
        .collect();
    if let Some(n) = search_name
        && let Some(hit) = found.iter().find(|s| s.to_lowercase() == n.to_lowercase())
    {
        return Some(hit.clone());
    }
    match search_name {
        // The search form is known and nothing matches it: not a title.
        Some(n) if !n.is_empty() => None,
        _ => found.into_iter().next(),
    }
}

/// TL string at `p`: length byte < 254 then bytes, or 254 and a 3-byte length; padded to 4.
fn tl_string(data: &[u8], p: usize) -> Option<String> {
    tl_string_at(data, p).map(|(s, _)| s)
}

/// As [`tl_string`], with the offset after the padding.
fn tl_string_at(data: &[u8], p: usize) -> Option<(String, usize)> {
    let first = *data.get(p)?;
    let (len, start) = if first < 254 {
        (first as usize, p + 1)
    } else if first == 254 {
        let l = data.get(p + 1..p + 4)?;
        (
            l[0] as usize | (l[1] as usize) << 8 | (l[2] as usize) << 16,
            p + 4,
        )
    } else {
        return None;
    };
    let bytes = data.get(start..start.checked_add(len)?)?;
    // Padding to a multiple of 4 must be there (and be zero).
    let end = start + len;
    let padded = (end - p).div_ceil(4) * 4 + p;
    if data.len() < padded || data[end..padded].iter().any(|&b| b != 0) {
        return None;
    }
    Some((String::from_utf8(bytes.to_vec()).ok()?, padded))
}

/// Registers `postbox_json`, the Telegram TL helpers (`tl_text`, `tl_from_id`, `tl_user`,
/// `tl_chat_title`) and `be_int` in a connection (deterministic, without side effects).
pub fn register(conn: &rusqlite::Connection) -> rusqlite::Result<()> {
    use rusqlite::functions::FunctionFlags;
    use rusqlite::types::ValueRef;
    let flags = FunctionFlags::SQLITE_UTF8
        | FunctionFlags::SQLITE_DETERMINISTIC
        | FunctionFlags::SQLITE_INNOCUOUS;
    conn.create_scalar_function("postbox_json", 2, flags, |ctx| {
        let ValueRef::Blob(b) = ctx.get_raw(0) else {
            return Ok(None);
        };
        let kind: String = ctx.get(1)?;
        let v = match kind.as_str() {
            "message" => decode_message(b),
            "object" => decode_object(b),
            _ => {
                return Err(rusqlite::Error::UserFunctionError(
                    "postbox_json: kind must be 'message' or 'object'".into(),
                ));
            }
        };
        Ok(v.map(|v| v.to_string()))
    })?;
    conn.create_scalar_function("tl_text", 2, flags, |ctx| {
        let ValueRef::Blob(b) = ctx.get_raw(0) else {
            return Ok(None);
        };
        let date: i64 = match ctx.get_raw(1) {
            ValueRef::Integer(i) => i,
            _ => return Ok(None),
        };
        Ok(tl_text(b, date))
    })?;
    conn.create_scalar_function("tl_from_id", 1, flags, |ctx| {
        let ValueRef::Blob(b) = ctx.get_raw(0) else {
            return Ok(None);
        };
        Ok(tl_from_id(b))
    })?;
    conn.create_scalar_function("tl_user", 3, flags, |ctx| {
        let (ValueRef::Blob(b), ValueRef::Integer(uid)) = (ctx.get_raw(0), ctx.get_raw(1)) else {
            return Ok(None);
        };
        let field: String = ctx.get(2)?;
        if !matches!(field.as_str(), "name" | "username" | "phone") {
            return Err(rusqlite::Error::UserFunctionError(
                "tl_user: field must be 'name', 'username' or 'phone'".into(),
            ));
        }
        Ok(tl_user(b, uid, &field))
    })?;
    conn.create_scalar_function("tl_chat_title", 3, flags, |ctx| {
        let (ValueRef::Blob(b), ValueRef::Integer(uid)) = (ctx.get_raw(0), ctx.get_raw(1)) else {
            return Ok(None);
        };
        let name = match ctx.get_raw(2) {
            ValueRef::Text(t) => std::str::from_utf8(t).ok(),
            _ => None,
        };
        Ok(tl_chat_title(b, uid, name))
    })?;
    conn.create_scalar_function("be_int", 3, flags, |ctx| {
        let ValueRef::Blob(b) = ctx.get_raw(0) else {
            return Ok(None);
        };
        let start: i64 = ctx.get(1)?;
        let len: i64 = ctx.get(2)?;
        Ok(be_int(b, start, len))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tl_sender() {
        let mut b = vec![0x42, 0x52, 0x34, 0x94, 0, 1, 0, 0, 0, 0, 0, 0, 7, 0, 0, 0];
        b.extend(0x5951_1722u32.to_le_bytes());
        b.extend(12345i64.to_le_bytes());
        assert_eq!(tl_from_id(&b), Some(12345));
        let mut c = vec![0x42, 0x52, 0x34, 0x94, 0, 1, 0, 0, 7, 0, 0, 0];
        c.extend(0xa2a5_371eu32.to_le_bytes());
        c.extend(777i64.to_le_bytes());
        assert_eq!(tl_from_id(&c), Some(-777));
        assert_eq!(tl_from_id(&[0u8; 30]), None);
    }

    fn tl_str(s: &str) -> Vec<u8> {
        let mut v = vec![s.len() as u8];
        v.extend_from_slice(s.as_bytes());
        while v.len() % 4 != 0 {
            v.push(0);
        }
        v
    }

    #[test]
    fn tl_user_fields() {
        // user: flags (access_hash, first, last, username), flags2, id, access_hash, strings.
        let mut d = 0xb1b8_cc83u32.to_le_bytes().to_vec();
        d.extend_from_slice(&0x0fu32.to_le_bytes());
        d.extend_from_slice(&0u32.to_le_bytes());
        d.extend_from_slice(&500_001i64.to_le_bytes());
        d.extend_from_slice(&[9; 8]);
        for s in ["Quilla", "Marrowind", "QuillaM"] {
            d.extend(tl_str(s));
        }
        assert_eq!(
            tl_user(&d, 500_001, "name").as_deref(),
            Some("Quilla Marrowind")
        );
        assert_eq!(tl_user(&d, 500_001, "username").as_deref(), Some("QuillaM"));
        assert_eq!(tl_user(&d, 500_001, "phone"), None);
        assert_eq!(
            tl_user(&d, 500_002, "name"),
            None,
            "another id: not this layout"
        );
        // One flags word, first name only.
        let mut d = 0x9384_58c1u32.to_le_bytes().to_vec();
        d.extend_from_slice(&0x02u32.to_le_bytes());
        d.extend_from_slice(&7i64.to_le_bytes());
        d.extend(tl_str("Borvin"));
        assert_eq!(tl_user(&d, 7, "name").as_deref(), Some("Borvin"));
        assert_eq!(tl_user(&d, 7, "username"), None);
        assert_eq!(tl_user(&d[..14], 7, "name"), None);
    }

    #[test]
    fn tl_chat_titles() {
        // channel: flags, flags2, id, access_hash, title.
        let mut ch = 0x1c32_b11cu32.to_le_bytes().to_vec();
        ch.extend_from_slice(&[0; 8]);
        ch.extend_from_slice(&700_001i64.to_le_bytes());
        ch.extend_from_slice(&[0; 8]); // an access hash that reads as an empty string
        ch.extend(tl_str("Harbour Friends"));
        assert_eq!(
            tl_chat_title(&ch, 700_001, Some("harbour friends")).as_deref(),
            Some("Harbour Friends")
        );
        assert_eq!(
            tl_chat_title(&ch, 700_001, None).as_deref(),
            Some("Harbour Friends")
        );
        assert_eq!(tl_chat_title(&ch, 700_001, Some("other")), None);
        // chatForbidden: id, title.
        let mut c = 0x6592_a1a7u32.to_le_bytes().to_vec();
        c.extend_from_slice(&5i64.to_le_bytes());
        c.extend(tl_str("Quay"));
        assert_eq!(tl_chat_title(&c, 5, Some("quay")).as_deref(), Some("Quay"));
        assert_eq!(tl_chat_title(&c, 6, Some("quay")), None);
    }

    #[test]
    fn tl_text_after_the_date() {
        // constructor, flags, id, peer (fake), date, string "Hi" (len 2 + 2 bytes + 1 pad), media id
        let date: i32 = 1_767_261_600;
        let mut b = vec![0x42, 0x52, 0x34, 0x94, 0, 0, 0, 0, 7, 0, 0, 0];
        b.extend(date.to_le_bytes());
        b.extend([2, b'H', b'i', 0]);
        b.extend([1, 2, 3, 4]);
        assert_eq!(tl_text(&b, date as i64).as_deref(), Some("Hi"));
        // Long form (254 + 3-byte length).
        let mut l = vec![0u8; 8];
        l.extend(date.to_le_bytes());
        let text = "x".repeat(300);
        l.extend([254, 44, 1, 0]);
        l.extend(text.as_bytes());
        assert_eq!(tl_text(&l, date as i64), Some(text));
        // Date only as part of another value with no valid string after it: none.
        let mut n = vec![0u8; 8];
        n.extend(date.to_le_bytes());
        n.extend([200, 1, 2]);
        assert_eq!(tl_text(&n, date as i64), None);
    }

    fn key(k: &str, t: u8) -> Vec<u8> {
        let mut v = vec![k.len() as u8];
        v.extend_from_slice(k.as_bytes());
        v.push(t);
        v
    }

    fn string(k: &str, s: &str) -> Vec<u8> {
        let mut v = key(k, 4);
        v.extend_from_slice(&(s.len() as i32).to_le_bytes());
        v.extend_from_slice(s.as_bytes());
        v
    }

    fn root(ty: u32, body: &[u8]) -> Vec<u8> {
        let mut v = key("_", 5);
        v.extend_from_slice(&ty.to_le_bytes());
        v.extend_from_slice(&(body.len() as i32).to_le_bytes());
        v.extend_from_slice(body);
        v
    }

    #[test]
    fn object_with_root_and_types() {
        let mut body = key("i", 1);
        body.extend_from_slice(&42i64.to_le_bytes());
        body.extend(string("fn", "Testa"));
        body.extend(key("ph", 8));
        body.extend_from_slice(&0i32.to_le_bytes());
        body.extend(key("n", 11));
        body.extend(key("b", 10));
        body.extend_from_slice(&2i32.to_le_bytes());
        body.extend_from_slice(&[0xab, 0xcd]);
        let v = decode_object(&root(7, &body)).expect("object");
        assert_eq!(
            v,
            json!({"i": 42, "fn": "Testa", "ph": [], "n": null,
                   "b": {"len": 2, "hex": "abcd"}, "_type": 7})
        );
        // Truncated: no result instead of nonsense.
        let full = root(7, &body);
        assert!(decode_object(&full[..full.len() - 1]).is_none());
        // Unknown type.
        assert!(decode_object(&key("x", 99)).is_none());
    }

    fn message_bytes(text: &str, incoming: bool, author: Option<i64>, attr: &[u8]) -> Vec<u8> {
        let mut v = vec![0u8];
        v.extend_from_slice(&5u32.to_le_bytes());
        v.extend_from_slice(&0u32.to_le_bytes());
        v.push(0);
        v.extend_from_slice(&(if incoming { 4u32 } else { 0 }).to_le_bytes());
        v.extend_from_slice(&0u32.to_le_bytes());
        v.push(0);
        match author {
            Some(a) => {
                v.push(1);
                v.extend_from_slice(&a.to_le_bytes());
            }
            None => v.push(0),
        }
        v.extend_from_slice(&(text.len() as i32).to_le_bytes());
        v.extend_from_slice(text.as_bytes());
        v.extend_from_slice(&1i32.to_le_bytes());
        v.extend_from_slice(&(attr.len() as i32).to_le_bytes());
        v.extend_from_slice(attr);
        v.extend_from_slice(&0i32.to_le_bytes());
        v.extend_from_slice(&0i32.to_le_bytes());
        v.extend_from_slice(&0i32.to_le_bytes());
        v
    }

    #[test]
    fn message_fields_and_tail() {
        let mut c = key("c", 0);
        c.extend_from_slice(&12i32.to_le_bytes());
        let b = message_bytes("hallo", true, Some(77), &root(9, &c));
        let m = decode_message(&b).expect("message");
        assert_eq!(m["text"], "hallo");
        assert_eq!(m["incoming"], true);
        assert_eq!(m["author_id"], 77);
        assert_eq!(m["attributes"], json!([{"c": 12, "_type": 9}]));
        assert_eq!(m["tail"], "00000000");
        assert!(m.get("forward").is_none());
        let out = decode_message(&message_bytes("x", false, None, &[])).expect("m");
        assert_eq!(out["incoming"], false);
        assert!(out.get("author_id").is_none());
        // Not a message entry, truncated, nonsensical count.
        assert!(decode_message(&[1, 0, 0]).is_none());
        assert!(decode_message(&b[..20]).is_none());
    }

    #[test]
    fn corrupt_messages_do_not_panic() {
        let mut c = key("c", 0);
        c.extend_from_slice(&12i32.to_le_bytes());
        let b = message_bytes("hallo", true, Some(77), &root(9, &c));
        for m in crate::value::corrupt_variants(&b, 3000) {
            let _ = decode_message(&m);
            let _ = decode_object(&m);
        }
    }

    #[test]
    fn sql_functions() {
        let c = rusqlite::Connection::open_in_memory().expect("db");
        register(&c).expect("register");
        let k: Vec<u8> = [
            &0x0000_0001_1450_ACF6u64.to_be_bytes()[..],
            &0i32.to_be_bytes(),
            &1_700_000_000i32.to_be_bytes(),
            &41i32.to_be_bytes(),
        ]
        .concat();
        let (peer, ts, id): (i64, i64, i64) = c
            .query_row(
                "SELECT be_int(?1, 1, 8), be_int(?1, 13, 4), be_int(?1, 17, 4)",
                [&k],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .expect("q");
        assert_eq!((peer, ts, id), (0x0000_0001_1450_ACF6, 1_700_000_000, 41));
        let none: Option<i64> = c
            .query_row("SELECT be_int(?1, 18, 4)", [&k], |r| r.get(0))
            .expect("q");
        assert_eq!(none, None);
        let b = message_bytes("hallo", true, Some(77), &[]);
        let t: String = c
            .query_row(
                "SELECT json_extract(postbox_json(?1, 'message'), '$.text')",
                [&b],
                |r| r.get(0),
            )
            .expect("q");
        assert_eq!(t, "hallo");
        assert!(
            c.query_row("SELECT postbox_json(?1, 'x')", [&b], |r| r
                .get::<_, Option<String>>(0))
                .is_err()
        );
    }
}
