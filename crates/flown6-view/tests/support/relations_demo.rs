//! Deterministic case file for the "Relations" view (ADR 0030), invented data without PII
//! (fantasy names, @example.org, +999 numbers, coordinates in the test rectangle 0..1).
//!
//! Contains: messages (sender as phone number, direction), a group, calls, e-mails, an
//! address book (one person with two numbers, one number in two entries with different
//! names) and locations at three places.

#![allow(dead_code)]

use flown6_case::{ArtifactRow, CaseWriter, SourceFileRow};
use std::path::Path;

/// 2026-03-01T08:00:00Z in milliseconds.
pub const T0: i64 = 1_772_352_000_000;

pub const SMS: &str = "android/org.example.sms/messages";
pub const CALLS: &str = "android/org.example.dialer/calls";
pub const MAIL: &str = "android/org.example.mail/messages";
pub const CONTACTS: &str = "android/org.example.contacts/contacts";
pub const PLACES: &str = "android/org.example.maps/track";

fn yaml(id: &str, title: &str, category: &str, fields: &str, views: &str) -> String {
    let package = id.split('/').nth(1).unwrap_or("org.example");
    format!(
        r#"schema: 1
id: {id}
version: 1
title: {title}
app: {{ package: {package}, versions: ["1.0"] }}
platform: android
category: {category}
source:
  kind: sqlite
  path_glob: "data/data/{package}/databases/data.db"
  query: "SELECT * FROM t"
fields:
{fields}{views}fixtures: [fixtures/{package}/1.0/data.db]
ground_truth: [truth/{package}/1.0/truth.jsonl]
"#
    )
}

fn descriptions() -> Vec<String> {
    vec![
        yaml(
            SMS,
            "Nachrichten",
            "messaging",
            "  id:        { from: id, type: string, key: true }\n  timestamp: { from: ts, type: datetime, format: unix_ms, tz: utc, label: Zeit }\n  chat:      { from: chat, type: string, label: Konversation }\n  sender:    { from: sender, type: string, label: Absender }\n  body:      { from: body, type: string, label: Text }\n  outgoing:  { from: from_me, type: boolean, label: Ausgehend }\n",
            "views:\n  chat: { thread: chat, sender: sender, body: body, time: timestamp, direction: outgoing }\n  timeline: [timestamp]\n",
        ),
        yaml(
            CALLS,
            "Anrufliste",
            "calls",
            "  id:         { from: id, type: string, key: true }\n  timestamp:  { from: ts, type: datetime, format: unix_ms, tz: utc, label: Zeit }\n  number:     { from: number, type: string, label: Nummer }\n  direction:  { from: direction, type: string, label: Richtung }\n  duration_s: { from: duration, type: integer, label: Dauer }\n",
            "views:\n  timeline: [timestamp]\n",
        ),
        yaml(
            MAIL,
            "E-Mails",
            "email",
            "  id:        { from: id, type: string, key: true }\n  timestamp: { from: ts, type: datetime, format: unix_ms, tz: utc, label: Zeit }\n  from:      { from: sender, type: string, label: Von }\n  to:        { from: recipients, type: string, label: An }\n  subject:   { from: subject, type: string, label: Betreff }\n",
            "views:\n  timeline: [timestamp]\n",
        ),
        yaml(
            CONTACTS,
            "Adressbuch",
            "contacts",
            "  id:           { from: id, type: string, key: true }\n  display_name: { from: name, type: string, label: Name }\n  phones:       { from: phones, type: string, nullable: true, label: Rufnummern }\n  email:        { from: email, type: string, nullable: true, label: E-Mail }\n",
            "",
        ),
        yaml(
            PLACES,
            "Standorte",
            "location",
            "  id:        { from: id, type: string, key: true }\n  timestamp: { from: ts, type: datetime, format: unix_ms, tz: utc, label: Zeit }\n  lat:       { from: lat, type: float, label: Breite }\n  lon:       { from: lon, type: float, label: Länge }\n",
            "views:\n  map: { lat: lat, lon: lon, time: timestamp, subject: device }\n  timeline: [timestamp]\n",
        ),
    ]
}

/// (name, phone numbers, e-mail)
const BOOK: [(&str, &str, &str); 9] = [
    (
        "Zephyrine Moss",
        "+999 555 0107; +999 555 0108",
        "zephyrine@example.org",
    ),
    ("Tobble Fenwick", "+999 555 0111", ""),
    ("Orla Quenby", "+999 555 0123", "orla@example.org"),
    ("Werkstatt Nordtor", "+999 555 0142", ""),
    ("Ilvy Sandmoor", "0999 555 0155", "ilvy@example.org"),
    ("Brannoch Tide", "+999 555 0166", ""),
    ("Haus am Leuchtturm", "+999 555 0190", ""),
    ("Marrin Vale", "+999 555 0190", ""),
    ("Fährbüro", "", "faehre@example.org"),
];

fn source(w: &CaseWriter, path: &str) -> i64 {
    let content = format!("demo:{path}");
    w.add_source_file(&SourceFileRow {
        path: path.into(),
        size: 4096,
        sha256: flown6_catalog::sha256_hex(content.as_bytes()),
        md5: "0".repeat(32),
        sha1: None,
        mtime: Some(T0 / 1000),
        ctime: Some(T0 / 1000),
        atime: None,
        btime: None,
        inode: None,
        local_times: None,
        ..Default::default()
    })
    .expect("source file")
}

/// Writes the case file to `path`.
pub fn build(path: &Path) {
    let yamls = descriptions();
    let descs: Vec<flown6_catalog::Description> = yamls
        .iter()
        .map(|y| flown6_catalog::parse_yaml(y).expect("demo yaml"))
        .collect();
    let w = CaseWriter::create(path).expect("create");
    for (k, v) in [
        ("engine_version", "demo-0.1.0"),
        ("catalog_commit", "demo"),
        ("image_kind", "directory"),
        ("created_at", "2026-10-28T00:00:00Z"),
    ] {
        w.set_meta(k, v).expect("meta");
    }
    for (y, d) in yamls.iter().zip(&descs) {
        w.add_description(
            &d.id,
            d.version,
            &flown6_catalog::sha256_hex(y.as_bytes()),
            y,
        )
        .expect("desc");
    }
    let mut n = 0u32;
    let mut add = |did: &str, file: i64, ts: Option<i64>, data: serde_json::Value| {
        n += 1;
        w.add_artifact(&ArtifactRow {
            description_id: did.into(),
            source_file_id: file,
            source_ref: format!("rowid:{n}"),
            ts: ts.map(|t| t * 1_000_000),
            data: data.to_string(),
            error: None,
            time_raw: None,
            raw_values: None,
            origin: None,
            ..Default::default()
        })
        .expect("artifact");
    };
    let file = |pkg: &str| source(&w, &format!("data/data/{pkg}/databases/data.db"));

    let book = file("org.example.contacts");
    for (i, (name, phones, email)) in BOOK.iter().enumerate() {
        let opt = |s: &str| (!s.is_empty()).then(|| s.to_string());
        add(
            CONTACTS,
            book,
            None,
            serde_json::json!({ "id": format!("c{i}"), "display_name": name, "phones": opt(phones), "email": opt(email) }),
        );
    }

    // Messages: one conversation per counterpart with different sizes, plus a group.
    let sms = file("org.example.sms");
    let lines = [
        "Treffen wir uns morgen am Nordtor?",
        "Ja, gegen acht. Ich bringe die Karte mit.",
        "Hast du die Seile schon geprüft?",
        "Alles bereit, nur der Proviant fehlt noch.",
        "Die Fähre fährt erst um zehn.",
    ];
    let peers = [
        ("+9995550107", 46u32),
        ("+9995550111", 31),
        ("+9995550123", 18),
        ("+9995550142", 9),
        ("+9995550166", 5),
        ("+9995550177", 3),
    ];
    let mut k = 0i64;
    for (number, count) in peers {
        for i in 0..count {
            k += 1;
            let outgoing = i % 3 == 0;
            add(
                SMS,
                sms,
                Some(T0 + k * 1_740_000),
                serde_json::json!({ "id": format!("m{k}"), "timestamp": T0 + k * 1_740_000, "chat": number, "sender": number,
                    "body": lines[(k as usize) % lines.len()], "outgoing": outgoing }),
            );
        }
    }
    for i in 0..12i64 {
        let sender = ["+9995550107", "+9995550123", "+9995550111"][(i % 3) as usize];
        add(
            SMS,
            sms,
            Some(T0 + 86_400_000 + i * 600_000),
            serde_json::json!({ "id": format!("g{i}"), "timestamp": T0 + 86_400_000 + i * 600_000, "chat": "Bergtour Planung", "sender": sender,
                "body": lines[(i as usize) % lines.len()], "outgoing": i % 4 == 3 }),
        );
    }

    let dialer = file("org.example.dialer");
    let calls = [
        ("+999 555 0108", "Outgoing", 7u32),
        ("+999 555 0111", "Incoming", 5),
        ("+999 555 0142", "Outgoing", 4),
        ("0999 555 0155", "Missed", 3),
        ("+999 555 0190", "Incoming", 2),
    ];
    let mut c = 0i64;
    for (number, direction, count) in calls {
        for _ in 0..count {
            c += 1;
            add(
                CALLS,
                dialer,
                Some(T0 + c * 5_400_000),
                serde_json::json!({ "id": format!("a{c}"), "timestamp": T0 + c * 5_400_000, "number": number, "direction": direction, "duration_s": 30 + c * 7 }),
            );
        }
    }

    let mail = file("org.example.mail");
    let mails = [
        (
            "Zephyrine Moss <zephyrine@example.org>",
            "quill@example.org",
            6u32,
        ),
        (
            "quill@example.org",
            "zephyrine@example.org; Orla <orla@example.org>",
            4,
        ),
        (
            "faehre@example.org",
            "quill@example.org, ilvy@example.org",
            3,
        ),
        ("orla@example.org", "faehre@example.org", 2),
    ];
    let mut m = 0i64;
    for (from, to, count) in mails {
        for _ in 0..count {
            m += 1;
            add(
                MAIL,
                mail,
                Some(T0 + m * 7_200_000),
                serde_json::json!({ "id": format!("e{m}"), "timestamp": T0 + m * 7_200_000, "from": from, "to": to, "subject": format!("Fahrplan {m}") }),
            );
        }
    }

    // Locations: three places, the first across two neighbouring grid cells.
    let maps = file("org.example.maps");
    let spots = [
        (0.4711, 0.3301, 40u32),
        (0.4731, 0.3302, 12),
        (0.6204, 0.5108, 22),
        (0.2050, 0.7420, 6),
    ];
    let mut p = 0i64;
    for (lat, lon, count) in spots {
        for i in 0..count {
            p += 1;
            let jitter = f64::from(i % 5) * 0.00002;
            add(
                PLACES,
                maps,
                Some(T0 + p * 900_000),
                serde_json::json!({ "id": format!("p{p}"), "timestamp": T0 + p * 900_000, "lat": lat + jitter, "lon": lon + jitter }),
            );
        }
    }

    let refs: Vec<&flown6_catalog::Description> = descs.iter().collect();
    w.finish(&refs).expect("finish");
}
