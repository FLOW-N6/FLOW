//! The API records against the canonical data layer (`docs/canonical-data-layer.md`).
//!
//! The project rule says the viewer's data stays compatible with that layer. This test makes the
//! rule checkable: every field the typed records of [`super::dto`] put on the wire is mapped to
//! what it corresponds to in the layer – a column or API field, a ground rule (Q1–Q8) or a
//! section – or marked as viewer-only with a reason. A new field without an entry, an entry
//! without a field, or a reference the document does not contain fails the test. The value rules
//! (time in milliseconds UTC, `deleted` never null, a stable key) are checked against the API in
//! `tests/api.rs` (`answers_follow_the_value_rules_of_the_canonical_layer`).

use super::dto::*;
use serde_json::{Value as J, json};

/// What a wire field corresponds to in the canonical layer.
#[derive(Debug)]
enum Maps {
    /// A column (`snake_case`, sections 3.x) or an API field (`camelCase`, section 6).
    To(&'static str),
    /// A ground rule of section 2 (`Q1` … `Q8`).
    Rule(&'static str),
    /// A section of the document, e.g. `3.5` (annotations).
    Section(&'static str),
    /// Not part of the layer (section 10); the reason is the documentation.
    ViewerOnly(&'static str),
}
use Maps::*;

const MAP: &[(&str, &str, Maps)] = &[
    // ArtifactRow – a record (3.2, 6.2)
    (
        "ArtifactRow",
        "id",
        ViewerOnly("row number of the case file; the stable key is recordKey"),
    ),
    ("ArtifactRow", "descriptionId", To("collection_key")),
    ("ArtifactRow", "sourceFileId", Rule("Q4")),
    ("ArtifactRow", "sourceRef", To("source_record_id")),
    ("ArtifactRow", "ts", To("event_at")),
    ("ArtifactRow", "tsNs", To("event_at")),
    ("ArtifactRow", "data", To("semantic_fields")),
    ("ArtifactRow", "error", Rule("Q5")),
    ("ArtifactRow", "path", Rule("Q4")),
    ("ArtifactRow", "sourceSha256", To("source_hash")),
    ("ArtifactRow", "tags", Section("3.5")),
    ("ArtifactRow", "comments", Section("3.5")),
    ("ArtifactRow", "bookmarked", Section("3.5")),
    ("ArtifactRow", "deleted", To("is_deleted")),
    ("ArtifactRow", "recordKey", To("record_key")),
    ("ArtifactRow", "timeRaw", To("time_label")),
    (
        "ArtifactRow",
        "lists",
        ViewerOnly("hash and term list matching (ADR 0019)"),
    ),
    ("ArtifactRow", "media", Section("4.4")),
    ("ArtifactRow", "duplicateCount", To("duplicateCount")),
    ("ArtifactRow", "rawValues", To("raw_values")),
    ("ArtifactRow", "origin", To("origin")),
    ("ArtifactRow", "localTimes", To("local_times")),
    ("ArtifactRow", "tsField", To("event_at_field")),
    // MediaRef – a file of a record (4.4, 4.6)
    ("MediaRef", "sha256", To("hash")),
    ("MediaRef", "md5", To("hash_algo")),
    ("MediaRef", "field", To("semantic_fields")),
    ("MediaRef", "mime", To("MimeType")),
    (
        "MediaRef",
        "size",
        ViewerOnly("file size from the media store"),
    ),
    ("MediaRef", "hasThumb", To("thumbnail")),
    ("MediaRef", "path", To("path")),
    (
        "MediaRef",
        "blocked",
        ViewerOnly("hash list \"block\" (ADR 0019)"),
    ),
    ("MediaRef", "available", To("previewStatus")),
    (
        "MediaRef",
        "match",
        ViewerOnly("how a media path was matched (ADR 0012)"),
    ),
    (
        "MediaRef",
        "candidates",
        ViewerOnly("number of files a media path matched (ADR 0012)"),
    ),
    (
        "MediaRef",
        "lists",
        ViewerOnly("hash and term list matching (ADR 0019)"),
    ),
    ("MediaRef", "stack", To("similar_key_strict")),
    ("MediaRef", "frames", To("frameIndex")),
    // ThreadRow – a conversation (3.3, 6.4)
    ("ThreadRow", "key", To("thread_key")),
    ("ThreadRow", "descriptionId", To("collection_key")),
    ("ThreadRow", "thread", To("thread_key")),
    ("ThreadRow", "lastActivity", To("time_end")),
    ("ThreadRow", "messageCount", To("message_count")),
    ("ThreadRow", "attachmentCount", To("attachment_count")),
    ("ThreadRow", "tags", Section("3.5")),
    ("ThreadRow", "comments", Section("3.5")),
    ("ThreadRow", "path", Rule("Q4")),
    ("ThreadRow", "sourceSha256", Rule("Q4")),
    ("ThreadRow", "participants", To("participants_summary")),
    ("ThreadRow", "participantCount", To("participant_count")),
    // SourceFile – provenance of a record (Q4)
    ("SourceFile", "id", Rule("Q4")),
    ("SourceFile", "path", Rule("Q4")),
    ("SourceFile", "size", Rule("Q4")),
    ("SourceFile", "sha256", Rule("Q4")),
    ("SourceFile", "md5", Rule("Q4")),
    ("SourceFile", "mtime", Rule("Q4")),
    ("SourceFile", "ctime", Rule("Q4")),
    ("SourceFile", "atime", Rule("Q4")),
    ("SourceFile", "btime", Rule("Q4")),
    ("SourceFile", "inode", Rule("Q4")),
    ("SourceFile", "localTimes", To("local_times")),
    ("SourceFile", "mtimeMs", Rule("Q4")),
    ("SourceFile", "ctimeMs", Rule("Q4")),
    ("SourceFile", "atimeMs", Rule("Q4")),
    ("SourceFile", "btimeMs", Rule("Q4")),
    ("SourceFile", "fnMtime", To("fn_times")),
    ("SourceFile", "fnCtime", To("fn_times")),
    ("SourceFile", "fnAtime", To("fn_times")),
    ("SourceFile", "fnBtime", To("fn_times")),
    ("SourceFile", "hashNote", To("hash_note")),
    ("SourceFile", "hashedBytes", To("hash_note")),
    // Extraction – how the file was read (description_files, Q5)
    ("Extraction", "variant", To("extraction")),
    ("Extraction", "uncovered", To("extraction")),
    ("Extraction", "error", Rule("Q5")),
    ("Extraction", "notes", To("extraction")),
    // DescriptionRef – classification of the collection (6.3 `provenance`)
    ("DescriptionRef", "id", To("provenance")),
    ("DescriptionRef", "version", To("provenance")),
    ("DescriptionRef", "sha256", To("provenance")),
    ("DescriptionRef", "title", To("provenance")),
    ("DescriptionRef", "status", To("provenance")),
    ("DescriptionRef", "seed", To("provenance")),
    (
        "DescriptionRef",
        "local",
        ViewerOnly("local description from FLOW Identify (ADR 0060)"),
    ),
    ("DescriptionRef", "excerpt", To("provenance")),
    ("DescriptionRef", "missing", To("provenance")),
    // TimelineCount – counters of the timeline (6.5)
    ("TimelineCount", "t", To("event_at")),
    ("TimelineCount", "descriptionId", To("collection_key")),
    ("TimelineCount", "count", Section("6.5")),
    ("TimelineCounts", "bucket", Section("6.5")),
    ("TimelineCounts", "rows", Section("6.5")),
    // GeoColumns – the map points column-wise (6.5 `geo/points/all`, Q7)
    (
        "GeoColumns",
        "id",
        ViewerOnly("row number of the record (delta-coded), opens its detail"),
    ),
    ("GeoColumns", "lat", To("latitude")),
    ("GeoColumns", "lon", To("longitude")),
    ("GeoColumns", "time", To("event_at")),
    ("GeoColumns", "label", To("location_label")),
    ("GeoColumns", "labels", To("location_label")),
    ("GeoColumns", "descriptionId", To("collection_key")),
    ("GeoColumns", "descriptionIds", To("collection_key")),
    ("GeoColumns", "source", To("sourceId")),
    ("GeoColumns", "sources", To("sourceId")),
    (
        "GeoColumns",
        "totalIsLowerBound",
        ViewerOnly("the map is capped; more points exist"),
    ),
    ("GeoColumns", "total", Section("6.5")),
    (
        "GeoColumns",
        "sampleEvery",
        ViewerOnly("truncated map: every n-th point in time order"),
    ),
    ("GeoColumns", "cells", Section("6.5")),
    // GeoCell – grid cells of the map (6.5 `geo/points/grid`)
    ("GeoCell", "lat", To("latitude")),
    ("GeoCell", "lon", To("longitude")),
    ("GeoCell", "count", Section("6.5")),
    ("GeoCell", "from", To("event_at")),
    ("GeoCell", "to", To("event_at")),
    ("GeoCell", "bounds", Section("6.5")),
    // Lanes – counters per lane and slice (6.5 `timeline/lanes`)
    ("Lanes", "from", To("event_at")),
    ("Lanes", "to", To("event_at")),
    ("Lanes", "buckets", Section("6.5")),
    ("Lanes", "min", To("event_at")),
    ("Lanes", "max", To("event_at")),
    ("Lanes", "lanes", Section("6.5")),
    // Histogram – records per time slice above the list
    ("Histogram", "min", To("event_at")),
    ("Histogram", "max", To("event_at")),
    (
        "Histogram",
        "counts",
        ViewerOnly("time histogram of the selection above the list"),
    ),
    // ColumnValues – choices of a column filter
    (
        "ColumnValues",
        "values",
        ViewerOnly("choices offered by a column filter"),
    ),
    (
        "ColumnValues",
        "distinct",
        ViewerOnly("number of distinct values of the column"),
    ),
    ("ValueCount", "value", To("semantic_fields")),
    (
        "ValueCount",
        "count",
        ViewerOnly("rows with this value in the selection"),
    ),
    // Tag, Note – annotations (3.5, 6.6)
    ("Tag", "id", Section("3.5")),
    ("Tag", "name", To("label")),
    ("Tag", "color", To("color")),
    (
        "Tag",
        "count",
        ViewerOnly("number of assignments, for the tag list"),
    ),
    ("Note", "id", Section("3.5")),
    ("Note", "target", To("target_key")),
    ("Note", "text", To("body")),
    ("Note", "author", Section("3.5")),
    ("Note", "createdAt", Section("3.5")),
    ("Note", "tagId", To("tag_id")),
    ("Note", "tagName", To("tagLabel")),
    ("Note", "tagColor", To("tagColor")),
    // Activity – the case's log of changes ("remains traceable", 3.5)
    ("Activity", "id", Section("3.5")),
    ("Activity", "at", Section("3.5")),
    ("Activity", "author", Section("3.5")),
    ("Activity", "action", Section("3.5")),
    ("Activity", "target", To("target_key")),
    ("Activity", "detail", Section("3.5")),
];

/// One instance of every typed record with every optional field set, so that serialisation
/// shows all wire fields.
fn samples() -> Vec<(&'static str, J)> {
    let media = MediaRef {
        sha256: "0".repeat(64),
        md5: Some("0".repeat(32)),
        field: "f".into(),
        mime: Some("image/jpeg".into()),
        size: Some(1),
        has_thumb: true,
        path: Some("/p".into()),
        blocked: false,
        available: Some("store".into()),
        r#match: Some("exact".into()),
        candidates: Some(1),
        lists: vec![],
        stack: J::Null,
        frames: vec![],
    };
    let row = ArtifactRow {
        id: 1,
        description_id: "d".into(),
        source_file_id: 1,
        source_ref: "1".into(),
        ts: Some(0),
        ts_ns: Some("0".into()),
        data: json!({}),
        error: None,
        path: "/p".into(),
        source_sha256: "0".repeat(64),
        tags: vec![],
        comments: 0,
        bookmarked: false,
        deleted: false,
        record_key: "k".into(),
        time_raw: None,
        lists: vec![],
        media: vec![media.clone()],
        duplicate_count: Some(1),
        raw_values: Some(json!({ "f": 1 })),
        origin: Some("wal".into()),
        local_times: Some(vec!["mtime".into()]),
        ts_field: Some("f".into()),
    };
    let thread = ThreadRow {
        key: "d|t".into(),
        description_id: "d".into(),
        thread: "t".into(),
        last_activity: None,
        message_count: 0,
        attachment_count: 0,
        tags: vec![],
        comments: 0,
        path: None,
        source_sha256: None,
        participants: None,
        participant_count: Some(0),
    };
    let file = SourceFileInfo {
        id: 1,
        path: "/p".into(),
        size: 0,
        sha256: String::new(),
        md5: String::new(),
        mtime: None,
        ctime: None,
        atime: None,
        btime: None,
        inode: None,
        local_times: vec!["mtime".into()],
        mtime_ms: Some(1),
        ctime_ms: Some(1),
        atime_ms: Some(1),
        btime_ms: Some(1),
        fn_mtime: Some(1),
        fn_ctime: Some(1),
        fn_atime: Some(1),
        fn_btime: Some(1),
        hash_note: Some("partial: x".into()),
        hashed_bytes: Some(1),
    };
    let extraction = Extraction {
        variant: Some("v".into()),
        uncovered: false,
        error: Some(String::new()),
        notes: vec![],
    };
    let desc = DescriptionRef {
        id: "d".into(),
        version: Some(1),
        sha256: Some(String::new()),
        title: Some(String::new()),
        status: Some("seed".into()),
        seed: Some(true),
        local: Some(None),
        excerpt: Some(String::new()),
        missing: Some(false),
    };
    let count = TimelineCount {
        t: 0,
        description_id: "d".into(),
        count: 1,
    };
    let counts = TimelineCounts {
        bucket: "day",
        rows: vec![count.clone()],
    };
    let mut points = GeoColumns::new(
        vec![GeoPoint {
            id: 1,
            lat: 0.0,
            lon: 0.0,
            time: Some(0),
            label: Some(String::new()),
            description_id: "d".into(),
            source: Some("s".into()),
        }],
        Some(false),
    );
    let cell = GeoCell {
        lat: 0.0,
        lon: 0.0,
        count: 1,
        from: Some(0),
        to: Some(0),
        bounds: [0.0; 4],
    };
    points.total = Some(1);
    points.sample_every = Some(1);
    points.cells = Some(vec![cell.clone()]);
    let lanes = Lanes {
        from: 0,
        to: 1,
        buckets: 1,
        min: None,
        max: None,
        lanes: Default::default(),
    };
    let histogram = Histogram::default();
    let value = ValueCount {
        value: String::new(),
        count: 1,
    };
    let values = ColumnValues {
        values: Some(vec![value.clone()]),
        distinct: Some(1),
    };
    let tag = flown6_case::notes::Tag {
        id: 1,
        name: "t".into(),
        color: "#000000".into(),
        count: 0,
    };
    let note = flown6_case::notes::Note {
        id: 1,
        target: "k".into(),
        text: String::new(),
        author: String::new(),
        created_at: 0,
        tag_id: 1,
        tag_name: "t".into(),
        tag_color: "#000000".into(),
    };
    let activity = flown6_case::activity::Activity {
        id: 1,
        at: 0,
        author: String::new(),
        action: "tag.set".into(),
        target: Some("k".into()),
        detail: Some(String::new()),
    };
    let v = |x: &dyn erased::Ser| x.to_json();
    vec![
        ("ArtifactRow", v(&row)),
        ("MediaRef", v(&media)),
        ("ThreadRow", v(&thread)),
        ("SourceFile", v(&file)),
        ("Extraction", v(&extraction)),
        ("DescriptionRef", v(&desc)),
        ("TimelineCount", v(&count)),
        ("TimelineCounts", v(&counts)),
        ("GeoColumns", v(&points)),
        ("GeoCell", v(&cell)),
        ("Lanes", v(&lanes)),
        ("Histogram", v(&histogram)),
        ("ValueCount", v(&value)),
        ("ColumnValues", v(&values)),
        ("Tag", v(&tag)),
        ("Note", v(&note)),
        ("Activity", v(&activity)),
    ]
}

mod erased {
    pub trait Ser {
        fn to_json(&self) -> serde_json::Value;
    }
    impl<T: serde::Serialize> Ser for T {
        fn to_json(&self) -> serde_json::Value {
            serde_json::to_value(self).expect("serialisable")
        }
    }
}

fn layer_doc() -> String {
    let p =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/canonical-data-layer.md");
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

/// Whether `word` occurs in `doc` as a whole identifier (not as part of a longer one).
fn mentions(doc: &str, word: &str) -> bool {
    let ident = |c: char| c.is_ascii_alphanumeric() || c == '_';
    doc.match_indices(word).any(|(i, _)| {
        let before = doc[..i].chars().next_back();
        let after = doc[i + word.len()..].chars().next();
        !before.is_some_and(ident) && !after.is_some_and(ident)
    })
}

#[test]
fn every_wire_field_is_mapped_to_the_canonical_layer() {
    let doc = layer_doc();
    let mut problems = vec![];
    let samples = samples();
    for (ty, value) in &samples {
        for field in value.as_object().expect("record is an object").keys() {
            if !MAP.iter().any(|(t, f, _)| t == ty && f == field) {
                problems.push(format!(
                    "{ty}.{field}: not mapped – add it to MAP in api/canonical.rs (column, rule, section or ViewerOnly)"
                ));
            }
        }
    }
    for (ty, field, maps) in MAP {
        let known = samples
            .iter()
            .any(|(t, v)| t == ty && v.get(*field).is_some());
        if !known {
            problems.push(format!("{ty}.{field}: in MAP but not on the wire"));
        }
        let ok = match maps {
            To(name) => mentions(&doc, name),
            Rule(q) => doc.contains(&format!("| {q} |")),
            Section(s) => doc.contains(&format!("### {s} ")),
            ViewerOnly(why) => !why.trim().is_empty(),
        };
        if !ok {
            problems.push(format!(
                "{ty}.{field}: {maps:?} not found in canonical-data-layer.md"
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}
