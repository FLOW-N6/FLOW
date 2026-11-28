//! Typed answers of the API (ADR 0081): the wire shape of the core records as Rust structs.
//!
//! The structs are the contract between the case file, the API and the frontend: `cargo test`
//! writes their TypeScript form to `web/src/adapter/generated/` (ts-rs, test builds only), and
//! `web/src/adapter/types.ts` builds on it, so a renamed, added or removed field fails the
//! TypeScript build instead of drifting. CI checks that the generated files are current.
//!
//! The rest of the pipeline (scan workers, page cache, `fill_media`) still passes rows on as
//! `serde_json::Value`; the structs fix the shape where a row is born.

use super::*;
use serde::Serialize;

/// Integer column, lossy: text is parsed, real is truncated, NULL/blob/unreadable → 0.
pub(crate) fn int_lossy(row: &Row, i: usize) -> i64 {
    opt_int_lossy(row, i).unwrap_or(0)
}

/// Integer column, lossy; NULL/blob/unreadable → None.
pub(crate) fn opt_int_lossy(row: &Row, i: usize) -> Option<i64> {
    match row.get_ref(i).ok()? {
        ValueRef::Integer(v) => Some(v),
        ValueRef::Real(v) => Some(v as i64),
        ValueRef::Text(t) => std::str::from_utf8(t).ok()?.trim().parse().ok(),
        ValueRef::Null | ValueRef::Blob(_) => None,
    }
}

/// Comma list of numbers from `group_concat`, sorted.
pub(crate) fn id_list_sorted(v: Option<String>) -> Vec<i64> {
    let mut ids: Vec<i64> = v
        .unwrap_or_default()
        .split(',')
        .filter_map(|x| x.parse::<i64>().ok())
        .collect();
    ids.sort_unstable();
    ids
}

/// Comma list of numbers from `group_concat`, in their order (not sorted).
pub(crate) fn ms_values(v: Option<String>) -> Vec<i64> {
    v.unwrap_or_default()
        .split(',')
        .filter_map(|x| x.parse::<i64>().ok())
        .collect()
}

/// One record in a list (artifacts, timeline events, messages, duplicates) and the base of the
/// detail.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../web/src/adapter/generated/",
        rename_all = "camelCase"
    )
)]
pub struct ArtifactRow {
    #[cfg_attr(test, ts(type = "number"))]
    pub id: i64,
    pub description_id: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub source_file_id: i64,
    pub source_ref: String,
    /// Primary time in milliseconds (UTC).
    #[cfg_attr(test, ts(type = "number | null"))]
    pub ts: Option<i64>,
    /// Exact value from the case file (nanoseconds) as text.
    pub ts_ns: Option<String>,
    /// The record's fields, always an object: a `data` column that is not a JSON object arrives
    /// as `{"_raw": "<text>"}`.
    #[cfg_attr(test, ts(type = "Record<string, unknown>"))]
    pub data: J,
    pub error: Option<String>,
    pub path: String,
    pub source_sha256: String,
    #[cfg_attr(test, ts(type = "number[]"))]
    pub tags: Vec<i64>,
    #[cfg_attr(test, ts(type = "number"))]
    pub comments: i64,
    pub bookmarked: bool,
    /// Deleted (Q3): recovered from an earlier state of the source (`sourceRef` `recovered:…`).
    pub deleted: bool,
    /// Stable key (ADR 0012); annotations point to `r:<recordKey>`.
    pub record_key: String,
    /// Raw values of the datetime fields before conversion, {field: value}; null without such values.
    #[cfg_attr(test, ts(type = "Record<string, string | number> | null"))]
    pub time_raw: Option<J>,
    /// Lists with hits in this record (list matching, ADR 0019).
    #[cfg_attr(test, ts(type = "number[]"))]
    pub lists: Vec<i64>,
    /// Media of the record; filled after paging (`fill_media`).
    pub media: Vec<MediaRef>,
    /// Further records in its duplicate group (ADR 0072); missing without duplicates.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub duplicate_count: Option<i64>,
    /// Raw values of the other fields whose value in `data` differs from the source (failed
    /// conversion, `values:` code, `zero_null`; ADR 0088), {field: value}. Only in the detail;
    /// missing without such fields and in older case files.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional, type = "Record<string, unknown>"))]
    pub raw_values: Option<J>,
    /// Where the content was read from if not simply from the file: `"wal"` = only in the SQLite
    /// WAL, not yet in the main file (ADR 0088). Only in the detail; missing otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional, type = "\"wal\""))]
    pub origin: Option<String>,
    /// Fields of the record whose time is local wall-clock time without zone, stored as if UTC:
    /// datetime fields declared `tz: local` (`artifacts.local_times`, schema 12) and, for records
    /// that are a file itself (`source.kind: file`), the file-system times of the file stored so
    /// (`mtime`, …; ADR 0088). The time of such a field is shown as stored, marked, and not
    /// converted to the display zone. Missing otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional, type = "string[]"))]
    pub local_times: Option<Vec<String>>,
    /// The field `ts` was taken from when the primary time field of the record is empty and
    /// `ts` fell back to the next timeline field with a value (`artifacts.ts_field`, schema 12).
    /// Missing when `ts` comes from the primary field (or is empty) and in older case files.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional, type = "string"))]
    pub ts_field: Option<String>,
}

/// A medium (file content by hash) referenced by a record.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../web/src/adapter/generated/",
        rename_all = "camelCase"
    )
)]
pub struct MediaRef {
    pub sha256: String,
    pub md5: Option<String>,
    pub field: String,
    pub mime: Option<String>,
    #[cfg_attr(test, ts(type = "number | null"))]
    pub size: Option<i64>,
    pub has_thumb: bool,
    pub path: Option<String>,
    pub blocked: bool,
    /// "store" | "image" | "file" (export) | null = hash and path only.
    pub available: Option<String>,
    /// How a path was matched (ADR 0012); null for embedded blobs and older case files.
    #[cfg_attr(test, ts(type = "\"exact\" | \"ancestor\" | \"name\" | null"))]
    pub r#match: Option<String>,
    /// Number of matching files (for "name" > 1: the longest common path won).
    #[cfg_attr(test, ts(type = "number | null"))]
    pub candidates: Option<i64>,
    /// Lists that hit this file (list matching, ADR 0019).
    #[cfg_attr(test, ts(type = "number[]"))]
    pub lists: Vec<i64>,
    /// Stack of near-identical images; null = stands alone.
    #[cfg_attr(
        test,
        ts(
            type = "{ strict: { key: string; size: number } | null; normal: { key: string; size: number } | null } | null"
        )
    )]
    pub stack: J,
    /// Filmstrip of a video: times of the stills (ms from start) in frame order; empty without one.
    #[cfg_attr(test, ts(type = "number[]"))]
    pub frames: Vec<i64>,
}

/// One conversation in the list (`/api/threads`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../web/src/adapter/generated/",
        rename_all = "camelCase"
    )
)]
pub struct ThreadRow {
    /// `<descriptionId>|<thread>`; annotations point to `t:<key>`.
    pub key: String,
    pub description_id: String,
    pub thread: String,
    /// Time of the last message in milliseconds (UTC).
    #[cfg_attr(test, ts(type = "number | null"))]
    pub last_activity: Option<i64>,
    #[cfg_attr(test, ts(type = "number"))]
    pub message_count: i64,
    #[cfg_attr(test, ts(type = "number"))]
    pub attachment_count: i64,
    #[cfg_attr(test, ts(type = "number[]"))]
    pub tags: Vec<i64>,
    #[cfg_attr(test, ts(type = "number"))]
    pub comments: i64,
    pub path: Option<String>,
    pub source_sha256: Option<String>,
    /// Participants line; null when unknown. Shortened to the first 50 names per field (byte
    /// order); `participantCount` gives the full number.
    pub participants: Option<String>,
    /// Number of distinct participants (senders and recipients); null when unknown.
    #[cfg_attr(test, ts(type = "number | null"))]
    pub participant_count: Option<i64>,
}

/// The source file of a record in the image (detail).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../web/src/adapter/generated/",
        rename = "SourceFile",
        rename_all = "camelCase"
    )
)]
pub struct SourceFileInfo {
    #[cfg_attr(test, ts(type = "number"))]
    pub id: i64,
    pub path: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub size: i64,
    pub sha256: String,
    pub md5: String,
    /// File system times in seconds (unix), as the file system delivered them.
    #[cfg_attr(test, ts(type = "number | null"))]
    pub mtime: Option<i64>,
    #[cfg_attr(test, ts(type = "number | null"))]
    pub ctime: Option<i64>,
    #[cfg_attr(test, ts(type = "number | null"))]
    pub atime: Option<i64>,
    #[cfg_attr(test, ts(type = "number | null"))]
    pub btime: Option<i64>,
    pub inode: Option<String>,
    /// Which of the times are local wall-clock time of the writing computer with an unknown zone,
    /// shown as if UTC (FAT, exFAT without offset, classic HFS; ADR 0088): `mtime`, `ctime`,
    /// `atime`, `btime`. Empty if all are UTC and in older case files.
    pub local_times: Vec<String>,
    /// The same times in Unix milliseconds where the file system keeps sub-second precision
    /// (schema 12); missing otherwise and in older case files.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub mtime_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub ctime_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub atime_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub btime_ms: Option<i64>,
    /// NTFS `$FILE_NAME` times in Unix milliseconds, next to the `$STANDARD_INFORMATION` times
    /// above (timestomping: they differ); missing for other file systems.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub fn_mtime: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub fn_ctime: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub fn_atime: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub fn_btime: Option<i64>,
    /// Why the hashes do not cover the whole file: `not hashed: …` (`sha256` empty) or
    /// `partial: …` (they cover the first `hashedBytes` bytes). Missing when the whole file was
    /// hashed.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub hash_note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub hashed_bytes: Option<i64>,
}

/// How the file of a record was read by its description (`description_files`, detail): variant,
/// uncovered structure, and whether the reading ended early (ADR 0088) – also without `run.json`.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../web/src/adapter/generated/",
        rename_all = "camelCase"
    )
)]
pub struct Extraction {
    /// The variant that applied; null if none.
    pub variant: Option<String>,
    /// The file is readable, but its structure is not covered.
    pub uncovered: bool,
    /// The error that ended the reading of the file: the records read up to then exist, the file
    /// is incomplete. Null if the reading finished.
    pub error: Option<String>,
    /// Limits that left the reading incomplete without an error (e.g. WAL history capped).
    pub notes: Vec<String>,
}

/// The description file a record was read with (detail); `missing` when the catalog lacks it.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../web/src/adapter/generated/",
        rename_all = "camelCase"
    )
)]
pub struct DescriptionRef {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub version: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub seed: Option<bool>,
    /// Local description (ADR 0060): its state; null for one from the official catalog.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional, type = "string | null"))]
    pub local: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub excerpt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub missing: Option<bool>,
}

/// Events per time slot and description (`/api/timeline`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../web/src/adapter/generated/",
        rename_all = "camelCase"
    )
)]
pub struct TimelineCount {
    /// Start of the slot in milliseconds (UTC).
    #[cfg_attr(test, ts(type = "number"))]
    pub t: i64,
    pub description_id: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub count: i64,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../../../web/src/adapter/generated/"))]
pub struct TimelineCounts {
    #[cfg_attr(test, ts(type = "\"hour\" | \"day\""))]
    pub bucket: &'static str,
    pub rows: Vec<TimelineCount>,
}

impl TimelineCounts {
    pub(crate) fn json(bucket: &'static str, rows: Vec<TimelineCount>) -> J {
        serde_json::to_value(TimelineCounts { bucket, rows }).unwrap_or(J::Null)
    }
    pub(crate) fn from_map(
        bucket: &'static str,
        counts: std::collections::BTreeMap<(i64, String), i64>,
    ) -> J {
        let rows = counts
            .into_iter()
            .map(|((t, description_id), count)| TimelineCount {
                t,
                description_id,
                count,
            })
            .collect();
        Self::json(bucket, rows)
    }
}

/// A point on the map: coordinates of a record (6.5). Internal row; the wire carries the points
/// column-wise as [`GeoColumns`].
#[derive(Debug, Clone, PartialEq)]
pub struct GeoPoint {
    pub id: i64,
    pub lat: f64,
    pub lon: f64,
    /// Time of the record in milliseconds (UTC).
    pub time: Option<i64>,
    pub label: Option<String>,
    pub description_id: String,
    /// Source of a merged case (first path component); added afterwards.
    pub source: Option<String>,
}

impl GeoPoint {
    /// Columns `id, lat, lon, time (ms), label, description_id`.
    pub(crate) fn from_row(r: &Row) -> rusqlite::Result<GeoPoint> {
        let real = |i| match r.get_ref(i) {
            Ok(ValueRef::Real(v)) => v,
            Ok(ValueRef::Integer(v)) => v as f64,
            _ => f64::NAN,
        };
        Ok(GeoPoint {
            id: int_lossy(r, 0),
            lat: real(1),
            lon: real(2),
            time: opt_int_lossy(r, 3),
            label: text_lossy(r, 4),
            description_id: text_lossy(r, 5).unwrap_or_default(),
            source: None,
        })
    }
}

/// The map points of `/api/locations` column-wise (6.5, "Spaltenformat für viele Punkte"): one
/// array per field, all of the same length, point `i` at index `i` of each. Repeated strings are
/// indices into a small dictionary, row numbers and times are delta-coded (sorted by time, so the
/// differences are short). Coordinates stay exact. `web/src/adapter/geocolumns.ts` decodes this into
/// `GeoPoint` objects.
#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../web/src/adapter/generated/",
        rename_all = "camelCase"
    )
)]
pub struct GeoColumns {
    /// Row numbers, delta-coded: `id[i] = id[i-1] + delta[i]`, the first relative to 0.
    #[cfg_attr(test, ts(type = "number[]"))]
    pub id: Vec<i64>,
    pub lat: Vec<f64>,
    pub lon: Vec<f64>,
    /// Time in milliseconds (UTC), delta-coded against the previous non-null time; null = none.
    #[cfg_attr(test, ts(type = "Array<number | null>"))]
    pub time: Vec<Option<i64>>,
    /// Index into `labels`; null = no label.
    pub label: Vec<Option<u32>>,
    pub labels: Vec<String>,
    /// Index into `descriptionIds`.
    pub description_id: Vec<u32>,
    pub description_ids: Vec<String>,
    /// Merged case: index into `sources`, null = unknown; absent for a single case.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub source: Option<Vec<Option<u32>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub sources: Option<Vec<String>>,
    /// More points exist than were delivered (the map is truncated, G1).
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub total_is_lower_bound: Option<bool>,
    /// Real number of points of the selection (in `bbox`, if given), also when truncated.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub total: Option<i64>,
    /// Truncated: the points are every `sampleEvery`-th point in time order (a time-stratified
    /// sample from the first to the last point), not the oldest ones.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional, type = "number"))]
    pub sample_every: Option<i64>,
    /// Truncated: all points of the selection counted in grid cells (`geo/points/grid`), so the
    /// map shows where the points not delivered are.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(test, ts(optional))]
    pub cells: Option<Vec<GeoCell>>,
}

/// A grid cell of the map (`geo/points/grid`): number and centre of the points in it, their time
/// span and the box they fill (click zooms to it).
#[derive(Debug, Clone, Serialize, Default, PartialEq)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(
    test,
    ts(
        export,
        export_to = "../../../web/src/adapter/generated/",
        rename_all = "camelCase"
    )
)]
pub struct GeoCell {
    /// Mean position of the points in the cell.
    pub lat: f64,
    pub lon: f64,
    #[cfg_attr(test, ts(type = "number"))]
    pub count: i64,
    /// Earliest and latest point time (ms UTC).
    #[cfg_attr(test, ts(type = "number | null"))]
    pub from: Option<i64>,
    #[cfg_attr(test, ts(type = "number | null"))]
    pub to: Option<i64>,
    /// `[west, south, east, north]` of the points in the cell.
    pub bounds: [f64; 4],
}

/// Strings to dictionary indices, in order of first occurrence.
#[derive(Default)]
struct Dict {
    index: HashMap<String, u32>,
    words: Vec<String>,
}

impl Dict {
    fn add(&mut self, s: String) -> u32 {
        if let Some(&i) = self.index.get(&s) {
            return i;
        }
        let i = self.words.len() as u32;
        self.words.push(s.clone());
        self.index.insert(s, i);
        i
    }
}

impl GeoColumns {
    pub(crate) fn new(points: Vec<GeoPoint>, total_is_lower_bound: Option<bool>) -> Self {
        let n = points.len();
        let mut c = GeoColumns {
            id: Vec::with_capacity(n),
            lat: Vec::with_capacity(n),
            lon: Vec::with_capacity(n),
            time: Vec::with_capacity(n),
            label: Vec::with_capacity(n),
            description_id: Vec::with_capacity(n),
            total_is_lower_bound,
            ..Default::default()
        };
        let (mut labels, mut descs, mut sources) =
            (Dict::default(), Dict::default(), Dict::default());
        let mut source = vec![];
        let any_source = points.iter().any(|p| p.source.is_some());
        let (mut last_id, mut last_time) = (0i64, 0i64);
        for p in points {
            c.id.push(p.id.wrapping_sub(last_id));
            last_id = p.id;
            c.lat.push(p.lat);
            c.lon.push(p.lon);
            c.time.push(p.time.map(|t| {
                let d = t.wrapping_sub(last_time);
                last_time = t;
                d
            }));
            c.label.push(p.label.map(|l| labels.add(l)));
            c.description_id.push(descs.add(p.description_id));
            if any_source {
                source.push(p.source.map(|s| sources.add(s)));
            }
        }
        c.labels = labels.words;
        c.description_ids = descs.words;
        if any_source {
            c.source = Some(source);
            c.sources = Some(sources.words);
        }
        c
    }

    #[cfg(test)]
    pub(crate) fn json(points: Vec<GeoPoint>, limit: usize) -> J {
        let lower = Some(points.len() >= limit);
        serde_json::to_value(GeoColumns::new(points, lower)).unwrap_or(J::Null)
    }

    pub(crate) fn with_total(mut self, total: i64) -> Self {
        self.total = Some(total);
        self
    }

    pub(crate) fn to_json(&self) -> J {
        serde_json::to_value(self).unwrap_or(J::Null)
    }
}

/// Events per lane and time slice (`/api/timeline/lanes`, 6.5).
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../../../web/src/adapter/generated/"))]
pub struct Lanes {
    /// Range in milliseconds (UTC), `to` exclusive.
    #[cfg_attr(test, ts(type = "number"))]
    pub from: i64,
    #[cfg_attr(test, ts(type = "number"))]
    pub to: i64,
    #[cfg_attr(test, ts(type = "number"))]
    pub buckets: i64,
    /// First and last event of the selection without the range.
    #[cfg_attr(test, ts(type = "number | null"))]
    pub min: Option<i64>,
    #[cfg_attr(test, ts(type = "number | null"))]
    pub max: Option<i64>,
    /// Lane (description group) → count per slice.
    #[cfg_attr(test, ts(type = "Record<string, number[]>"))]
    pub lanes: std::collections::BTreeMap<String, Vec<i64>>,
}

impl Lanes {
    pub(crate) fn json(self) -> J {
        serde_json::to_value(self).unwrap_or(J::Null)
    }
}

/// Records per time slice of the selection (`/api/artifacts/histogram`, thread list).
#[derive(Debug, Clone, Default, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../../../web/src/adapter/generated/"))]
pub struct Histogram {
    /// First and last time in milliseconds (UTC); null without times.
    #[cfg_attr(test, ts(type = "number | null"))]
    pub min: Option<i64>,
    #[cfg_attr(test, ts(type = "number | null"))]
    pub max: Option<i64>,
    #[cfg_attr(test, ts(type = "number[]"))]
    pub counts: Vec<i64>,
}

impl Histogram {
    pub(crate) fn json(min: Option<i64>, max: Option<i64>, counts: Vec<i64>) -> J {
        serde_json::to_value(Histogram { min, max, counts }).unwrap_or(J::Null)
    }
}

/// One value of a column with its count.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../../../web/src/adapter/generated/"))]
pub struct ValueCount {
    pub value: String,
    #[cfg_attr(test, ts(type = "number"))]
    pub count: i64,
}

/// Values of a column in the selection (`/api/artifacts/values`); `values` is null when there are
/// too many to offer.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(test, derive(ts_rs::TS))]
#[cfg_attr(test, ts(export, export_to = "../../../web/src/adapter/generated/"))]
pub struct ColumnValues {
    pub values: Option<Vec<ValueCount>>,
    #[cfg_attr(test, ts(type = "number | null"))]
    pub distinct: Option<i64>,
}

impl ColumnValues {
    pub(crate) fn json(values: Option<Vec<ValueCount>>, distinct: Option<i64>) -> J {
        serde_json::to_value(ColumnValues { values, distinct }).unwrap_or(J::Null)
    }
}
