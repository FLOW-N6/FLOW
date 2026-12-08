//! Types of the description file v1 (see `catalog/schema/description.v1.json`).

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};

/// `tz: local` of a datetime field: local wall-clock time with an unknown zone.
pub const TZ_LOCAL: &str = "local";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Description {
    pub schema: u32,
    /// Catalog level this file needs (ADR 0078); `None` = 1. Computed and checked by
    /// `flowN6 validate`, see [`crate::level`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires: Option<u32>,
    pub id: String,
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<Status>,
    pub app: App,
    pub platform: Platform,
    pub category: String,
    pub source: Source,
    pub fields: IndexMap<String, Field>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub views: Option<Views>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maps_to: Option<MapsTo>,
    #[serde(default)]
    pub fixtures: Vec<String>,
    #[serde(default)]
    pub ground_truth: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub derived_from: Vec<DerivedFrom>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verified_by: Vec<Verification>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub authors: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generated_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seeded_at: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Ported from public sources, not checked against real data.
    Seed,
    /// At least one third-party verification via `flowN6 verify`.
    Verified,
    /// Without confirmed ground truth; not merged.
    Draft,
    /// Checked against a test device with ground truth (default for contributions).
    Tested,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Seed => "seed",
            Status::Verified => "verified",
            Status::Draft => "draft",
            Status::Tested => "tested",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct App {
    pub package: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default)]
    pub versions: Vec<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Platform {
    Android,
    Ios,
    Windows,
    Macos,
    Linux,
    /// ChromeOS (Chromebook): Chrome profile under `…/mount/user/`, Android apps via ARC++ (ADR 0058).
    Chromeos,
}

impl Platform {
    pub fn as_str(self) -> &'static str {
        match self {
            Platform::Android => "android",
            Platform::Ios => "ios",
            Platform::Windows => "windows",
            Platform::Macos => "macos",
            Platform::Linux => "linux",
            Platform::Chromeos => "chromeos",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Sqlite,
    Plist,
    Json,
    Xml,
    Leveldb,
    File,
    Binary,
    Segb,
    /// Text file, one row per match of `pattern` (logs).
    Text,
    /// E-mail (`.eml`, `.emlx`): header, text and attachments of a message.
    Email,
    /// MDPlist records (Spotlight), also embedded in other files (journals).
    Mdplist,
    /// ESE database (`.edb`/`.dat`: WebCache, SRUM, Windows Search), one row per record
    /// of the table `table` (ADR 0038).
    Ese,
    /// Windows event log (`.evtx`), one row per event (ADR 0039).
    Evtx,
    /// Registry hive (regf), one row per value or key under `key` (ADR 0039).
    Registry,
    /// Windows prefetch (`.pf`, also MAM-compressed), one row per file (ADR 0039).
    Prefetch,
    /// Shortcut (`.lnk`) or jump list (`*.automaticDestinations-ms`), ADR 0039.
    Lnk,
    /// NTFS change journal (`$UsnJrnl:$J`), one row per entry (ADR 0039).
    Usnjrnl,
    /// ShimCache / AppCompatCache from the SYSTEM hive, one entry per program (ADR 0044).
    Shimcache,
    /// ShellBags: opened folders from the BagMRU tree (ADR 0044).
    Shellbags,
    /// Cryptographic artifacts (AESCrypt, OpenPGP keys/messages, GnuPG keybox and
    /// private keys, BitLocker recovery keys), one record per object (ADR 0040).
    Crypto,
    /// Crash dump: kernel dump (bugcheck) or user-mode minidump (process, exception), ADR 0053.
    Crashdump,
    /// Command history of bash/zsh/fish, one command per row with time (ADR 0058).
    ShellHistory,
    /// macOS file system events from `.fseventsd`, one event per row (ADR 0058).
    Fsevents,
    /// Commits of a git repository (matched file: its `HEAD`), one row per commit; messengers
    /// that keep conversations as git repositories (Jami).
    Git,
    /// Data exports of apps and providers (ADR 0085), structure in `layout`: `whatsapp_txt`
    /// (chat export as text), `telegram_json` (Telegram Desktop `result.json`),
    /// `takeout_records` / `takeout_semantic` (Google location history), `meta_messages`
    /// (Facebook/Instagram messages JSON).
    Export,
    /// Table: CSV/TSV text or an Excel workbook (`.xlsx`), one row per data row, columns by the
    /// header (ADR 0089). `table` names the sheet, `layout` the format if not detected
    /// (`csv`, `tsv`, `semicolon`, `pipe`, `xlsx`), `rows: no_header` for files without a header.
    Table,
    /// OneNote section (`.one`, one row per page) or notebook table of contents (`.onetoc2`,
    /// one row per section), ADR 0092.
    Onenote,
}

impl SourceKind {
    pub fn as_str(self) -> &'static str {
        match self {
            SourceKind::Sqlite => "sqlite",
            SourceKind::Plist => "plist",
            SourceKind::Json => "json",
            SourceKind::Xml => "xml",
            SourceKind::Leveldb => "leveldb",
            SourceKind::File => "file",
            SourceKind::Binary => "binary",
            SourceKind::Segb => "segb",
            SourceKind::Text => "text",
            SourceKind::Email => "email",
            SourceKind::Mdplist => "mdplist",
            SourceKind::Ese => "ese",
            SourceKind::Evtx => "evtx",
            SourceKind::Registry => "registry",
            SourceKind::Prefetch => "prefetch",
            SourceKind::Lnk => "lnk",
            SourceKind::Usnjrnl => "usnjrnl",
            SourceKind::Crypto => "crypto",
            SourceKind::Shimcache => "shimcache",
            SourceKind::Shellbags => "shellbags",
            SourceKind::Crashdump => "crashdump",
            SourceKind::ShellHistory => "shell_history",
            SourceKind::Fsevents => "fsevents",
            SourceKind::Git => "git",
            SourceKind::Export => "export",
            SourceKind::Table => "table",
            SourceKind::Onenote => "onenote",
        }
    }
}

/// `source.unmatched` of a `text` description: lines the pattern does not match.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Unmatched {
    /// Count them into an extraction note (default).
    #[default]
    Report,
    /// The pattern picks lines on purpose; the others are not records.
    Expected,
}

impl Unmatched {
    pub fn is_report(&self) -> bool {
        *self == Unmatched::Report
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Source {
    pub kind: SourceKind,
    pub path_glob: String,
    /// Only for `sqlite`: a single SELECT.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// Read files referenced by a row as a new column (bytes), optionally
    /// decrypted: `{ content: { path: column, decrypt: signal_attachment, key: …, size: … } }`.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub files: IndexMap<String, FileRead>,
    /// Only for `text`: regular expression per line; named groups become columns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    /// Only for `text`: `pattern` runs over the whole file instead of per line (`(?ms)`), every match
    /// yields a row – for entries spanning several lines (INI-like files), ADR 0058.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub multiline: bool,
    /// Only for `text` (per line): what non-empty lines that `pattern` does not match mean.
    /// `report` (default) counts them into an extraction note of the file (Q5: nothing dropped
    /// silently); `expected` for patterns that pick lines on purpose (catalog level 4).
    #[serde(default, skip_serializing_if = "Unmatched::is_report")]
    pub unmatched: Unmatched,
    /// For `plist`/`json`/`xml`: JSONPath subset, selects the rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// For `leveldb`: how values are read (`blob`, `json`, `string`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    /// For `ese`: name of the table; `*` stands for any characters (`Container_*`). Every row
    /// also carries `_table` (table name) and, for records marked as deleted,
    /// `_deleted: true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table: Option<String>,
    /// For `registry`: key path as a glob with `/` (case-insensitive), e.g.
    /// `Microsoft/Windows/CurrentVersion/{Run,RunOnce}`; `CurrentControlSet` is resolved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// For `registry`: `values` (default, one row per value) or `keys` (one per key).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rows: Option<String>,
    /// For `git`: `jami` adds the `jami_*` columns of a Jami conversation repository (sender
    /// account and name, direction, conversation title, display text, transferred file), read
    /// from the account files next to it. For `export` (required): the structure of the export,
    /// see [`SourceKind::Export`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<String>,
    /// For `ese`: values from another table as a new column, e.g.
    /// `{ container: { table: Containers, key: ContainerId, column: Name } }`.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub lookup: IndexMap<String, Lookup>,
    /// Only rows whose value at the path (as with `from`; for `ese` also columns from `lookup`)
    /// matches the regular expression, e.g. `{ container: "^(History|MSHist)" }` or
    /// `{ event_id: "^(4624|4625)$" }`. Several entries must all match. All source kinds.
    #[serde(default, rename = "where", skip_serializing_if = "IndexMap::is_empty")]
    pub where_: IndexMap<String, String>,
    /// For `leveldb`: only keys with this prefix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_prefix: Option<String>,
    /// For `binary`: path of the `.ksy` file relative to `catalog/`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ksy: Option<String>,
    /// For `binary`: path in the parsed tree that yields the rows (JSONPath subset).
    /// For `segb`: turns one entry into several rows, the match is under `item`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub records: Option<String>,
    /// Columns of the row that are decoded before the fields are read. Every column automatically
    /// gets the field `<column>_raw` with the whole tree, so nothing is lost.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub decode: IndexMap<String, DecodeSteps>,
    /// For `file`: only files of these kinds, detected by content (`image`, `video`, `audio`, `pdf`,
    /// `office`, `text`), or the pseudo-kinds `extension_mismatch` (extension does not match the
    /// content) and `hidden_data` (hidden attribute, alternate data stream, MFT slack), ADR 0037,
    /// as well as `renamed_executable` (program name does not match the version resource), ADR 0054.
    /// Empty = all files.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub types: Vec<String>,
    /// Several structures of the same artifact, the first matching one applies. What counts is the
    /// content of the file, not the app version.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variants: Vec<Variant>,
    /// Only for `sqlite`: neighbouring files in the same folder, attached read-only (`ATTACH … AS <alias>`),
    /// e.g. `{ protected: "Protected Index" }`. The query addresses them as `<alias>.<table>`.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub attach: IndexMap<String, String>,
    /// Only for `sqlite`: columns older schemas do not know, `{ table: [column, …] }`. If one is
    /// missing, the query sees it as NULL (temporary view of the same name), instead of needing its own
    /// variant (ADR 0059). If the table is missing entirely, it is empty with these columns.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub optional_columns: IndexMap<String, Vec<String>>,
    /// Only for `sqlite`: tables whose name carries an account or chat id (`Chat_<md5>`,
    /// `playedItemIds_<uid>`), `{ name: "pattern_*" }`. The query sees one temporary view `name`
    /// over all matching tables with the same columns as the first, plus `_table` (the
    /// real table name). Without a matching table the view does not exist.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub table_union: IndexMap<String, String>,
    /// Only for `sqlite`: encrypted database; only the temp copy is decrypted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cipher: Option<Cipher>,
}

/// Encryption of an SQLite database and where the key comes from.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Cipher {
    pub kind: CipherKind,
    /// Plaintext header of page 1 in bytes (`cipher_plaintext_header_size`, e.g. 32); 0 = salt
    /// in the first 16 bytes of the file.
    #[serde(default)]
    pub plaintext_header: u32,
    pub key: KeySpec,
}

/// A file in the image whose path is in a column (`source.files`).
/// Lookup in another ESE table (ADR 0038).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Lookup {
    /// Table in which to look up.
    pub table: String,
    /// Column of the row with the key.
    pub key: String,
    /// Key column of the looked-up table; defaults to `key`.
    #[serde(default, rename = "match", skip_serializing_if = "Option::is_none")]
    pub match_: Option<String>,
    /// Column of the looked-up table whose value is taken over.
    pub column: String,
    /// Read a binary value as text: `utf16` (UTF-16LE, e.g. SRUM app names in `IdBlob`) or `sid`
    /// (binary Windows SID → `S-1-5-…`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct FileRead {
    /// Column with the path: relative to a directory above the source file (the nearest match
    /// from the inside out) or absolute in the image.
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decrypt: Option<FileDecrypt>,
    /// Column with the key (bytes), required with `decrypt`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Column with the length of the plaintext; the content is truncated to it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FileDecrypt {
    /// Signal (iOS) attachment: IV (16) ‖ AES-256-CBC (PKCS#7) ‖ HMAC-SHA256 (32) over IV and
    /// ciphertext; key 64 bytes (32 AES, 32 HMAC).
    SignalAttachment,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CipherKind {
    /// SQLCipher 4 with default parameters (AES-256-CBC, HMAC-SHA512, PBKDF2 256 000 iterations).
    Sqlcipher4,
    /// Only for `plist`: the file is a plist list `[Nonce, Tag, Ciphertext]` (data),
    /// AES-256-GCM, key 32 bytes raw; the plaintext is again a plist (Apple records,
    /// e.g. "Find My"/searchpartyd).
    AesGcmRecord,
    /// For `json` and `plist`: the file is a plist dictionary with `encryptedData`
    /// (12-byte nonce ‖ ciphertext ‖ 16-byte tag), ChaCha20-Poly1305, key from the keychain; the
    /// plaintext is a plist or JSON ("Find My" caches since iOS 17). A file that is not such a
    /// container is read as it is (older versions store the same data unencrypted).
    ChachapolyRecord,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct KeySpec {
    /// Entry of class `genp` in the keychain; `*` as a wildcard.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keychain: Option<KeychainQuery>,
    /// Instead of the keychain: file in the image whose content is the key (file name only, searched
    /// in the directory of the source file and above, the nearest match wins), e.g. `.tempkey`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    pub format: KeyFormat,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct KeychainQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access_group: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum KeyFormat {
    /// 32 bytes key + 16 bytes salt (`PRAGMA key = "x'…'"` with 96 hex characters).
    RawWithSalt,
    /// 32 bytes key, salt from the file.
    Raw,
    /// Password; key via PBKDF2-HMAC-SHA512, salt from the file.
    Passphrase,
    /// Keychain value is a plist with `symmetricKey.key.data` (32 bytes), as CryptoKit keys are
    /// stored; 32 raw bytes are taken as they are.
    CryptokitPlist,
}

impl Source {
    /// The source as it applies to a variant: what the variant specifies replaces the source's
    /// value. The result itself has no variants any more.
    pub fn for_variant(&self, v: &Variant) -> Source {
        let pick = |a: &Option<String>, b: &Option<String>| a.clone().or_else(|| b.clone());
        Source {
            query: pick(&v.query, &self.query),
            path: pick(&v.path, &self.path),
            key_prefix: pick(&v.key_prefix, &self.key_prefix),
            ksy: pick(&v.ksy, &self.ksy),
            records: pick(&v.records, &self.records),
            variants: Vec::new(),
            ..self.clone()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Variant {
    pub name: String,
    pub requires: Requires,
    /// Attested app or system versions; documentation only, controls nothing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub versions: Vec<String>,
    /// Only with `sqlite`: a single `SELECT` checked after `requires`; the variant matches only if
    /// the first column of its first row is true (non-zero). For structures that differ in content,
    /// not in schema, e.g. a half-migrated database whose new table holds no real rows yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_prefix: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ksy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub records: Option<String>,
    /// Except for `sqlite` (there `AS`): new column name → path in the row. This keeps `fields`
    /// the same for all variants, even if a protobuf field number changes.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub map: IndexMap<String, String>,
}

/// How a variant is recognized.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum Requires {
    /// `sqlite`: table → columns that must be present.
    Tables(IndexMap<String, Vec<String>>),
    /// Otherwise: paths as with `from`; each must occur in at least one row.
    Paths(Vec<String>),
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Decode {
    Protobuf,
    /// Binary or XML plist, NSKeyedArchiver archives resolved (like `kind: plist`).
    Plist,
    /// JSON text (also in bytes).
    Json,
    /// zlib stream; a single leading marker byte is skipped.
    Zlib,
    /// gzip stream.
    Gzip,
    /// CBOR (RFC 8949).
    Cbor,
    /// Resolve percent encoding (URL, form: `+` = space) into text.
    Url,
    /// Resolve HTML entities (`&amp;`, `&lt;`, `&#228;`, …) into text.
    Html,
    /// MDPlist (`DE BA 00 01`, Spotlight attributes).
    Mdplist,
    /// typedstream (NSArchiver, `attributedBody` of messages): the text of the NSString.
    Typedstream,
    /// ROT13 (letters shifted by 13), e.g. program names in UserAssist.
    Rot13,
    /// Readable UTF-16LE strings (NUL-terminated, 4 characters or more) of a binary value:
    /// `{ all: [...], last: [...] }`, `last` counted from the end (`last[0]` = last string).
    Utf16Strings,
    /// Base64 text (standard or URL alphabet, whitespace allowed) to bytes.
    Base64,
    /// UTF-16LE bytes to text (e.g. after `base64` for PowerShell `-EncodedCommand`).
    Utf16le,
}

/// One decoding step or several in sequence on the same value (`[zlib, protobuf]`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum DecodeSteps {
    One(Decode),
    Many(Vec<Decode>),
}

impl DecodeSteps {
    pub fn steps(&self) -> &[Decode] {
        match self {
            DecodeSteps::One(d) => std::slice::from_ref(d),
            DecodeSteps::Many(v) => v,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FieldType {
    String,
    Integer,
    Float,
    Boolean,
    Datetime,
    Blob,
    MediaRef,
    Json,
}

impl FieldType {
    pub fn as_str(self) -> &'static str {
        match self {
            FieldType::String => "string",
            FieldType::Integer => "integer",
            FieldType::Float => "float",
            FieldType::Boolean => "boolean",
            FieldType::Datetime => "datetime",
            FieldType::Blob => "blob",
            FieldType::MediaRef => "media_ref",
            FieldType::Json => "json",
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DatetimeFormat {
    UnixS,
    UnixMs,
    UnixUs,
    UnixNs,
    AppleCocoaS,
    AppleCocoaNs,
    WebkitUs,
    Filetime,
    Iso8601,
    OleDate,
    /// Common Log Format (Apache, Nginx): `10/Feb/2015:12:01:23 -0800`.
    Clf,
    /// Text in the layout of the field's `pattern` (ADR 0089), e.g. `%d.%m.%Y %H:%M`.
    Pattern,
}

impl DatetimeFormat {
    pub const ALL: [DatetimeFormat; 12] = [
        DatetimeFormat::UnixS,
        DatetimeFormat::UnixMs,
        DatetimeFormat::UnixUs,
        DatetimeFormat::UnixNs,
        DatetimeFormat::AppleCocoaS,
        DatetimeFormat::AppleCocoaNs,
        DatetimeFormat::WebkitUs,
        DatetimeFormat::Filetime,
        DatetimeFormat::Iso8601,
        DatetimeFormat::OleDate,
        DatetimeFormat::Clf,
        DatetimeFormat::Pattern,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            DatetimeFormat::UnixS => "unix_s",
            DatetimeFormat::UnixMs => "unix_ms",
            DatetimeFormat::UnixUs => "unix_us",
            DatetimeFormat::UnixNs => "unix_ns",
            DatetimeFormat::AppleCocoaS => "apple_cocoa_s",
            DatetimeFormat::AppleCocoaNs => "apple_cocoa_ns",
            DatetimeFormat::WebkitUs => "webkit_us",
            DatetimeFormat::Filetime => "filetime",
            DatetimeFormat::Iso8601 => "iso8601",
            DatetimeFormat::OleDate => "ole_date",
            DatetimeFormat::Clf => "clf",
            DatetimeFormat::Pattern => "pattern",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Field {
    pub from: String,
    #[serde(rename = "type")]
    pub ty: FieldType,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub key: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub nullable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<DatetimeFormat>,
    /// `utc`, `local` (local wall-clock time of the writing device, zone unknown: stored as if
    /// UTC and marked per record, `artifacts.local_times`; catalog level 5) or name of a field
    /// whose value carries the zone (offset). A value with its own offset (ISO `Z`, `+01:00`)
    /// always uses that offset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tz: Option<String>,
    /// Source column (or path) holding the untouched value when `from` is computed in the query
    /// (e.g. a unit scaled by a `CASE`): its value becomes the raw value (`time_raw`,
    /// `raw_values`) instead of the computed one (catalog level 5, decision engine-F11).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<String>,
    /// Documented exception for a unit chosen by the value's magnitude in the query (`CASE WHEN
    /// x < 1e11 …`): why no schema signal (variant) can tell the unit. Without it `flowN6
    /// validate` warns about such a `CASE` (catalog level 5, canonical layer 4.2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub magnitude: Option<String>,
    /// With `format: pattern`: layout of the text (`%Y %y %m %d %H %I %M %S %f %p %b %z`,
    /// everything else literal), ADR 0089.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Read a protobuf varint with ZigZag encoding (`sint32`/`sint64`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub zigzag: bool,
    /// Only for `string`: bytes that are not UTF-8 or contain control characters are returned as
    /// `0x…` (hex) instead of as an error –
    /// for values that can be text or binary data (keychain entries and the like).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub binary_as_hex: bool,
    /// The value 0 counts as NULL, e.g. an unset FILETIME (otherwise 1601-01-01).
    /// Only meaningful together with `nullable: true`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub zero_null: bool,
    /// Only for `string`: value table for codes (`{1: outgoing, 2: incoming}`). A value without
    /// an entry comes through unchanged as text – nothing is lost.
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    pub values: IndexMap<String, String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Views {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat: Option<ChatView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub map: Option<MapView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gallery: Option<GalleryView>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeline: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ChatView {
    pub thread: String,
    pub sender: String,
    pub body: String,
    pub time: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct MapView {
    pub lat: String,
    pub lon: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Whose positions the points are (geo-rel G2, catalog level 5): `device` = where the device
    /// (its owner) was, in time order; without the field `other` (shared locations of other
    /// people, searches, saved places, cell towers, …). Tracks, daily routes, stops, meetings
    /// and the device ↔ place facts of the relations are built only from `device` points.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<MapSubject>,
}

impl MapView {
    /// Whether the points are positions of the device (see [`MapView::subject`]).
    pub fn is_device(&self) -> bool {
        self.subject == Some(MapSubject::Device)
    }
}

/// Subject of the points of a map view ([`MapView::subject`]).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum MapSubject {
    Device,
    Other,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct GalleryView {
    pub media: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct MapsTo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub case: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct DerivedFrom {
    pub project: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    pub license: String,
    pub what: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Verification {
    pub by: String,
    pub package: String,
    pub date: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_version: Option<String>,
}

impl Description {
    /// Category for display and filter. Case files before ADR 0018 still carry `category: filesystem`
    /// for media and documents of the file system; they belong in "Media" or "Documents".
    pub fn effective_category(&self) -> &str {
        if self.category == "filesystem" && self.app.package == "filesystem" {
            match self.id.rsplit('/').next() {
                Some("media") => return "media",
                Some("documents") => return "documents",
                _ => {}
            }
        }
        self.category.as_str()
    }

    /// Not listed in the data tree nor in a category or group scope (ADR 0082): the file system
    /// timestamps, one row per file, repeat the file system view. Their records stay in "All",
    /// in the search, in the timeline and on direct selection of the description.
    pub fn hidden(&self) -> bool {
        self.app.package == "filesystem" && self.effective_category() == "filesystem"
    }

    /// Rank of a description whose record is the file itself (`source.kind: file`), for
    /// "Each file once" (`fileOnce`); `None` for all others (rows of a database etc. are
    /// never merged). Smaller = preferred: app-specific (recycle bin) before
    /// media/documents before the hints (hidden, wrong extension) before the timestamps. Same
    /// rule in the viewer (`query::file_once`), in the precomputation (`flown6_case::derived`) and in
    /// `web/src/adapter/sql.ts`.
    pub fn file_rank(&self) -> Option<u8> {
        if self.source.kind != SourceKind::File {
            return None;
        }
        Some(if self.app.package != "filesystem" {
            0
        } else {
            match self.effective_category() {
                "media" | "documents" => 1,
                "filesystem" => 3,
                _ => 2,
            }
        })
    }

    /// Status with default: without a value a contribution counts as `tested`.
    pub fn status(&self) -> Status {
        if !self.verified_by.is_empty() {
            return Status::Verified;
        }
        self.status.unwrap_or(Status::Tested)
    }

    /// The primary datetime field: first field from `views.timeline`, otherwise `views.chat.time`,
    /// otherwise the first datetime field in declaration order.
    pub fn primary_time_field(&self) -> Option<&str> {
        if let Some(views) = &self.views {
            if let Some(tl) = &views.timeline
                && let Some(f) = tl.first()
            {
                return Some(f.as_str());
            }
            if let Some(chat) = &views.chat {
                return Some(chat.time.as_str());
            }
        }
        self.fields
            .iter()
            .find(|(_, f)| f.ty == FieldType::Datetime)
            .map(|(k, _)| k.as_str())
    }

    /// All datetime fields that take part in the timeline.
    pub fn timeline_fields(&self) -> Vec<&str> {
        if let Some(tl) = self.views.as_ref().and_then(|v| v.timeline.as_ref()) {
            return tl.iter().map(String::as_str).collect();
        }
        self.fields
            .iter()
            .filter(|(_, f)| f.ty == FieldType::Datetime)
            .map(|(k, _)| k.as_str())
            .collect()
    }

    /// Name of the typed SQL view in the case file, e.g. `android.com_example_chat.messages`.
    pub fn view_name(&self) -> String {
        let mut parts = self.id.splitn(3, '/');
        let platform = parts.next().unwrap_or_default();
        let package = parts.next().unwrap_or_default().replace(['.', '-'], "_");
        let artifact = parts.next().unwrap_or_default();
        format!("{platform}.{package}.{artifact}")
    }

    pub fn artifact_name(&self) -> &str {
        self.id.rsplit('/').next().unwrap_or(&self.id)
    }
}
