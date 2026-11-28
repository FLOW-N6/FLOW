//! Exchange formats of device verification (ADR 0024): submission `flown6-verification/1`
//! and coverage snapshot `flown6-coverage/1`, canonical form and Ed25519 signature.
//!
//! The schema is strict (`deny_unknown_fields`) and admits no content: no chat names,
//! texts, record times, counts, paths or identifiers. The central DB checks with
//! the same code.

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

pub const SUBMISSION_FORMAT: &str = "flown6-verification/1";
pub const COVERAGE_FORMAT: &str = "flown6-coverage/1";
/// Maximum size of a submission in bytes (upload and import).
pub const MAX_SUBMISSION_BYTES: usize = 256 * 1024;
/// Maximum number of results in a submission.
pub const MAX_RESULTS: usize = 64;
/// Platforms as in the catalog.
pub const PLATFORMS: &[&str] = &["android", "ios", "macos", "windows", "linux", "chromeos"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Check {
    AppsComplete,
    AppMissing,
    ThreadPresent,
    ThreadCount,
    ThreadBounds,
    Message,
    MessageLookup,
    Record,
}

impl Check {
    pub fn as_str(self) -> &'static str {
        match self {
            Check::AppsComplete => "apps_complete",
            Check::AppMissing => "app_missing",
            Check::ThreadPresent => "thread_present",
            Check::ThreadCount => "thread_count",
            Check::ThreadBounds => "thread_bounds",
            Check::Message => "message",
            Check::MessageLookup => "message_lookup",
            Check::Record => "record",
        }
    }

    pub fn parse(s: &str) -> Option<Check> {
        serde_json::from_value(Value::String(s.to_string())).ok()
    }

    /// Checks that belong to a description (all except the app checks).
    pub fn has_description(self) -> bool {
        !matches!(self, Check::AppsComplete | Check::AppMissing)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Ok,
    Deviation,
    NotCheckable,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Ok => "ok",
            Outcome::Deviation => "deviation",
            Outcome::NotCheckable => "not_checkable",
        }
    }

    pub fn parse(s: &str) -> Option<Outcome> {
        serde_json::from_value(Value::String(s.to_string())).ok()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Deviation {
    Missing,
    Time,
    Sender,
    Direction,
    Content,
    Attachment,
    Count,
    Other,
}

impl Deviation {
    pub fn as_str(self) -> &'static str {
        match self {
            Deviation::Missing => "missing",
            Deviation::Time => "time",
            Deviation::Sender => "sender",
            Deviation::Direction => "direction",
            Deviation::Content => "content",
            Deviation::Attachment => "attachment",
            Deviation::Count => "count",
            Deviation::Other => "other",
        }
    }

    pub fn parse(s: &str) -> Option<Deviation> {
        serde_json::from_value(Value::String(s.to_string())).ok()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tool {
    pub version: String,
    pub catalog_commit: String,
    pub catalog_content_hash: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Device {
    pub platform: String,
    pub os_version: String,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    pub name: String,
    pub organisation: String,
    pub contact: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reviewer {
    /// Publicly visible.
    pub alias: String,
    /// Ed25519, 32 Bytes, Base64.
    pub public_key: String,
    /// Known only to the operator of the central DB.
    pub identity: Identity,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResultEntry {
    pub check: Check,
    pub description_id: Option<String>,
    pub description_version: Option<i64>,
    pub description_sha256: Option<String>,
    pub variant: Option<String>,
    pub app_version: Option<String>,
    pub outcome: Outcome,
    pub deviation: Option<Deviation>,
    /// Only for `app_missing`: name of an app that FLOW did not decode.
    pub app_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Submission {
    pub format: String,
    pub id: String,
    pub created_at: String,
    pub tool: Tool,
    pub device: Device,
    pub reviewer: Reviewer,
    pub results: Vec<ResultEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum FormatError {
    #[error("Invalid submission: {0}")]
    Invalid(String),
    #[error("Invalid signature")]
    BadSignature,
}

fn invalid(msg: impl Into<String>) -> FormatError {
    FormatError::Invalid(msg.into())
}

/// Text of allowed characters, length in characters.
fn check_text(
    field: &str,
    v: &str,
    min: usize,
    max: usize,
    ok: impl Fn(char) -> bool,
) -> Result<(), FormatError> {
    let n = v.chars().count();
    if n < min || n > max {
        return Err(invalid(format!(
            "{field}: length {n} (allowed {min}–{max})"
        )));
    }
    if let Some(c) = v.chars().find(|c| !ok(*c)) {
        return Err(invalid(format!("{field}: character {c:?} not allowed")));
    }
    Ok(())
}

fn version_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ' | '(' | ')')
}

fn free_char(c: char) -> bool {
    !c.is_control()
}

fn is_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `YYYY-MM-DDTHH:MM:SSZ`, a valid point in time (month, day of month, hour, minute, second).
fn is_utc_seconds(s: &str) -> bool {
    let b = s.as_bytes();
    let shape = b.len() == 20
        && b.iter().enumerate().all(|(i, c)| match i {
            4 | 7 => *c == b'-',
            10 => *c == b'T',
            13 | 16 => *c == b':',
            19 => *c == b'Z',
            _ => c.is_ascii_digit(),
        });
    if !shape {
        return false;
    }
    let num = |from: usize, len: usize| -> u32 {
        b[from..from + len]
            .iter()
            .fold(0, |n, c| n * 10 + u32::from(c - b'0'))
    };
    let (y, mo, d) = (num(0, 4), num(5, 2), num(8, 2));
    let days = match mo {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        2 => 28,
        _ => return false,
    };
    (1..=days).contains(&d) && num(11, 2) <= 23 && num(14, 2) <= 59 && num(17, 2) <= 59
}

fn is_uuid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => *c == b'-',
            _ => c.is_ascii_hexdigit() && !c.is_ascii_uppercase(),
        })
}

/// Major version of the operating system: the part before the first dot or space.
pub fn os_major(os_version: &str) -> String {
    os_version
        .trim()
        .split(['.', ' '])
        .next()
        .unwrap_or("")
        .to_string()
}

pub fn check_alias(alias: &str) -> Result<(), FormatError> {
    check_text("reviewer.alias", alias, 2, 40, |c| {
        c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')
    })
}

pub fn check_identity(i: &Identity) -> Result<(), FormatError> {
    check_text("reviewer.identity.name", i.name.trim(), 1, 120, free_char)?;
    check_text(
        "reviewer.identity.organisation",
        &i.organisation,
        0,
        120,
        free_char,
    )?;
    check_text("reviewer.identity.contact", &i.contact, 0, 120, free_char)
}

pub fn check_os_version(v: &str) -> Result<(), FormatError> {
    check_text("device.os_version", v, 1, 32, version_char)?;
    if !v.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return Err(invalid("device.os_version: must start with a digit"));
    }
    Ok(())
}

pub fn check_app_version(v: &str) -> Result<(), FormatError> {
    check_text("app_version", v, 1, 32, version_char)
}

impl ResultEntry {
    fn validate(&self, i: usize) -> Result<(), FormatError> {
        let at = |f: &str| format!("results[{i}].{f}");
        if self.check.has_description() {
            let id = self
                .description_id
                .as_deref()
                .ok_or_else(|| invalid(at("description_id missing")))?;
            check_text(&at("description_id"), id, 3, 200, |c| {
                c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '/')
            })?;
            if !id.contains('/') {
                return Err(invalid(at("description_id: platform/app/name expected")));
            }
            match self.description_version {
                Some(v) if (1..=1_000_000).contains(&v) => {}
                _ => return Err(invalid(at("description_version missing or invalid"))),
            }
            if !self
                .description_sha256
                .as_deref()
                .is_some_and(|h| is_hex(h, 64))
            {
                return Err(invalid(at(
                    "description_sha256: 64 hex characters expected",
                )));
            }
            if let Some(v) = &self.variant {
                check_text(&at("variant"), v, 1, 64, |c| {
                    c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_')
                })?;
            }
        } else if self.description_id.is_some()
            || self.description_version.is_some()
            || self.description_sha256.is_some()
            || self.variant.is_some()
        {
            return Err(invalid(at("app checks name no description")));
        }
        if let Some(v) = &self.app_version {
            check_app_version(v).map_err(|e| invalid(format!("results[{i}]: {e}")))?;
        }
        match (self.outcome, self.deviation) {
            (Outcome::Deviation, None) => return Err(invalid(at("deviation missing"))),
            (Outcome::Ok | Outcome::NotCheckable, Some(_)) => {
                return Err(invalid(at("deviation only with outcome = deviation")));
            }
            _ => {}
        }
        match (self.check, &self.app_name) {
            (Check::AppMissing, Some(n)) => {
                check_text(&at("app_name"), n.trim(), 1, 64, free_char)?
            }
            (Check::AppMissing, None) => return Err(invalid(at("app_name missing"))),
            (_, Some(_)) => return Err(invalid(at("app_name only with app_missing"))),
            _ => {}
        }
        if self.check == Check::AppMissing && self.outcome != Outcome::Deviation {
            return Err(invalid(at("app_missing is always a deviation")));
        }
        Ok(())
    }
}

impl Submission {
    /// Checks form and value ranges (not the signature).
    pub fn validate(&self) -> Result<(), FormatError> {
        if self.format != SUBMISSION_FORMAT {
            return Err(invalid(format!("format: {SUBMISSION_FORMAT} expected")));
        }
        if !is_uuid(&self.id) {
            return Err(invalid("id: lower-case UUID expected"));
        }
        if !is_utc_seconds(&self.created_at) {
            return Err(invalid("created_at: YYYY-MM-DDTHH:MM:SSZ expected"));
        }
        check_text("tool.version", &self.tool.version, 1, 40, version_char)?;
        check_text(
            "tool.catalog_commit",
            &self.tool.catalog_commit,
            0,
            80,
            |c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+' | ':'),
        )?;
        check_text(
            "tool.catalog_content_hash",
            &self.tool.catalog_content_hash,
            0,
            80,
            |c| c.is_ascii_alphanumeric() || matches!(c, ':' | '-'),
        )?;
        if !PLATFORMS.contains(&self.device.platform.as_str()) {
            return Err(invalid("device.platform unknown"));
        }
        check_os_version(&self.device.os_version)?;
        check_alias(&self.reviewer.alias)?;
        check_identity(&self.reviewer.identity)?;
        public_key(&self.reviewer.public_key)?;
        if self.results.is_empty() || self.results.len() > MAX_RESULTS {
            return Err(invalid(format!(
                "results: 1–{MAX_RESULTS} entries expected"
            )));
        }
        for (i, r) in self.results.iter().enumerate() {
            r.validate(i)?;
        }
        Ok(())
    }

    /// Canonical form without `signature`: basis of the signature.
    pub fn signing_bytes(&self) -> Vec<u8> {
        let mut s = self.clone();
        s.signature = None;
        let v = serde_json::to_value(&s).unwrap_or(Value::Null);
        canonical(&v).into_bytes()
    }

    /// Signs with the reviewer's key; sets `reviewer.public_key` accordingly.
    pub fn sign(&mut self, key: &SigningKey) {
        self.reviewer.public_key = B64.encode(key.verifying_key().to_bytes());
        self.signature = None;
        let sig = key.sign(&self.signing_bytes());
        self.signature = Some(B64.encode(sig.to_bytes()));
    }

    /// Checks the signature against `reviewer.public_key`.
    pub fn verify_signature(&self) -> Result<(), FormatError> {
        let key = public_key(&self.reviewer.public_key)?;
        let raw = self
            .signature
            .as_deref()
            .ok_or_else(|| invalid("signature missing"))?;
        let bytes = B64.decode(raw).map_err(|_| FormatError::BadSignature)?;
        let sig = Signature::from_slice(&bytes).map_err(|_| FormatError::BadSignature)?;
        key.verify_strict(&self.signing_bytes(), &sig)
            .map_err(|_| FormatError::BadSignature)
    }

    /// Reads a submission, checks size, schema, values and signature.
    pub fn parse_verified(bytes: &[u8]) -> Result<Submission, FormatError> {
        if bytes.len() > MAX_SUBMISSION_BYTES {
            return Err(invalid(format!(
                "larger than {} KiB",
                MAX_SUBMISSION_BYTES / 1024
            )));
        }
        let s: Submission = serde_json::from_slice(bytes).map_err(|e| invalid(e.to_string()))?;
        s.validate()?;
        s.verify_signature()?;
        Ok(s)
    }

    /// Readable JSON file (preview, storage).
    pub fn to_pretty(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }
}

fn public_key(b64: &str) -> Result<VerifyingKey, FormatError> {
    let b = B64
        .decode(b64)
        .map_err(|_| invalid("reviewer.public_key: Base64 expected"))?;
    let arr: [u8; 32] = b
        .try_into()
        .map_err(|_| invalid("reviewer.public_key: 32 bytes expected"))?;
    VerifyingKey::from_bytes(&arr).map_err(|_| invalid("reviewer.public_key invalid"))
}

/// Canonical JSON: object keys sorted, without whitespace. Numbers as written by serde_json
/// (the schema knows only integers).
pub fn canonical(v: &Value) -> String {
    let mut out = String::new();
    write_canonical(v, &mut out);
    out
}

fn write_canonical(v: &Value, out: &mut String) {
    match v {
        Value::Object(m) => {
            let sorted: BTreeMap<&String, &Value> = m.iter().collect();
            out.push('{');
            for (i, (k, v)) in sorted.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).unwrap_or_default());
                out.push(':');
                write_canonical(v, out);
            }
            out.push('}');
        }
        Value::Array(a) => {
            out.push('[');
            for (i, v) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(v, out);
            }
            out.push(']');
        }
        other => out.push_str(&serde_json::to_string(other).unwrap_or_default()),
    }
}

/// An entry of the snapshot: how well a coverage key is backed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CoverageEntry {
    pub description_id: String,
    pub description_sha256: String,
    pub variant: Option<String>,
    pub platform: String,
    pub os_major: String,
    /// Distinct confirmed reviewers.
    pub reviewers: u32,
    /// Distinct reviewers not yet confirmed.
    #[serde(default)]
    pub pending_reviewers: u32,
    pub checks: u32,
    pub ok: u32,
    pub deviations: u32,
    pub last_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Coverage {
    pub format: String,
    pub generated_at: String,
    pub entries: Vec<CoverageEntry>,
}

/// Key of a coverage (ADR 0024): hash of the description, variant, platform, major version.
pub type CoverageKey = (String, Option<String>, String, String);

impl Coverage {
    pub fn parse(bytes: &[u8]) -> Result<Coverage, FormatError> {
        let c: Coverage = serde_json::from_slice(bytes).map_err(|e| invalid(e.to_string()))?;
        if c.format != COVERAGE_FORMAT {
            return Err(invalid(format!("format: {COVERAGE_FORMAT} expected")));
        }
        Ok(c)
    }

    pub fn index(&self) -> std::collections::HashMap<CoverageKey, &CoverageEntry> {
        self.entries
            .iter()
            .map(|e| {
                (
                    (
                        e.description_sha256.clone(),
                        e.variant.clone(),
                        e.platform.clone(),
                        e.os_major.clone(),
                    ),
                    e,
                )
            })
            .collect()
    }
}

/// Unix seconds as `YYYY-MM-DDTHH:MM:SSZ`.
pub fn utc_seconds(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // Howard Hinnant, civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

pub fn now_utc() -> String {
    utc_seconds(crate::notes::now_ms() / 1000)
}

/// Random UUID (version 4).
pub fn random_uuid() -> String {
    let mut b = [0u8; 16];
    let _ = getrandom::fill(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[0..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..32]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> SigningKey {
        SigningKey::from_bytes(&[7u8; 32])
    }

    pub(crate) fn sample() -> Submission {
        Submission {
            format: SUBMISSION_FORMAT.into(),
            id: random_uuid(),
            created_at: utc_seconds(1_794_000_000),
            tool: Tool {
                version: "0.1.0".into(),
                catalog_commit: "abc123".into(),
                catalog_content_hash: "sha256:00ff".into(),
            },
            device: Device {
                platform: "ios".into(),
                os_version: "18.1".into(),
            },
            reviewer: Reviewer {
                alias: "lab-07".into(),
                public_key: String::new(),
                identity: Identity {
                    name: "Erika Muster".into(),
                    organisation: "Labor".into(),
                    contact: "erika@example.org".into(),
                },
            },
            results: vec![
                ResultEntry {
                    check: Check::Message,
                    description_id: Some("ios/net.example.chat/messages".into()),
                    description_version: Some(3),
                    description_sha256: Some("a".repeat(64)),
                    variant: Some("v2".into()),
                    app_version: Some("24.20.1".into()),
                    outcome: Outcome::Deviation,
                    deviation: Some(Deviation::Time),
                    app_name: None,
                },
                ResultEntry {
                    check: Check::AppMissing,
                    description_id: None,
                    description_version: None,
                    description_sha256: None,
                    variant: None,
                    app_version: None,
                    outcome: Outcome::Deviation,
                    deviation: Some(Deviation::Missing),
                    app_name: Some("Threema".into()),
                },
            ],
            signature: None,
        }
    }

    #[test]
    fn sign_and_verify_roundtrip() {
        let mut s = sample();
        s.sign(&key());
        s.validate().expect("valid");
        let bytes = s.to_pretty().into_bytes();
        let back = Submission::parse_verified(&bytes).expect("verified");
        assert_eq!(back, s);
    }

    #[test]
    fn tampering_breaks_signature() {
        let mut s = sample();
        s.sign(&key());
        s.results[0].outcome = Outcome::Ok;
        s.results[0].deviation = None;
        assert_eq!(s.verify_signature(), Err(FormatError::BadSignature));
    }

    #[test]
    fn unknown_fields_are_rejected() {
        let mut s = sample();
        s.sign(&key());
        let mut v = serde_json::to_value(&s).expect("json");
        v["results"][0]["text"] = Value::String("Hallo".into());
        let err = Submission::parse_verified(&serde_json::to_vec(&v).expect("bytes"));
        assert!(matches!(err, Err(FormatError::Invalid(_))));
        let mut v = serde_json::to_value(&s).expect("json");
        v["case_name"] = Value::String("Fall".into());
        assert!(Submission::parse_verified(&serde_json::to_vec(&v).expect("bytes")).is_err());
    }

    #[test]
    fn rules_of_the_schema() {
        // Signed so that `reviewer.public_key` is set: otherwise `validate` would already fail on it
        // and the cases below would check nothing.
        let valid = || {
            let mut s = sample();
            s.sign(&key());
            s
        };
        valid().validate().expect("baseline valid");
        let mut s = valid();
        s.results[0].deviation = None;
        assert!(s.validate().is_err());
        let mut s = valid();
        s.results[1].app_name = None;
        assert!(s.validate().is_err());
        let mut s = valid();
        s.results[0].app_name = Some("x".into());
        assert!(s.validate().is_err());
        let mut s = valid();
        s.device.os_version = "iOS 18".into();
        assert!(s.validate().is_err());
        let mut s = valid();
        s.results[0].description_sha256 = Some("xyz".into());
        assert!(s.validate().is_err());
        // Form is right, but not a point in time: would distort `last_at` and the "newer" comparison.
        for bad in [
            "9999-99-99T99:99:99Z",
            "2026-13-01T00:00:00Z",
            "2026-02-30T00:00:00Z",
            "2026-11-09T24:00:00Z",
            "2026-11-09T18:60:00Z",
        ] {
            let mut s = valid();
            s.created_at = bad.into();
            assert!(s.validate().is_err(), "{bad}");
        }
        let mut s = valid();
        s.created_at = "2024-02-29T23:59:59Z".into();
        s.validate().expect("leap day");
    }

    #[test]
    fn canonical_sorts_keys_recursively() {
        let v: Value =
            serde_json::from_str(r#"{"b":1,"a":{"d":[{"z":1,"y":"ü"}],"c":null}}"#).expect("json");
        assert_eq!(
            canonical(&v),
            r#"{"a":{"c":null,"d":[{"y":"ü","z":1}]},"b":1}"#
        );
    }

    #[test]
    fn helpers() {
        assert_eq!(utc_seconds(0), "1970-01-01T00:00:00Z");
        assert_eq!(utc_seconds(1_709_210_096), "2024-02-29T12:34:56Z");
        assert!(is_uuid(&random_uuid()));
        assert_eq!(os_major("18.1.2"), "18");
        assert_eq!(os_major("14"), "14");
    }
}
