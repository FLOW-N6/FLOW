//! Deterministic demo/test case file with invented, PII-free data
//! (fantasy names, @example.org, +999 numbers, coordinates in the test rectangle 0..1).
//!
//! Contains: chat with `views.chat` (3 conversations, attachments), gallery with real small PNGs in
//! the media store, map with two time fields, browser history, a seed description file, an
//! artifact with a conversion error and a media item that is missing from the store.

#![allow(dead_code)]

use flown6_case::{ArtifactRow, CaseWriter, MediaMatch, MediaRow, SourceFileRow};
use std::path::{Path, PathBuf};

pub struct Demo {
    pub case: PathBuf,
    pub store: PathBuf,
    /// Media in the store (SHA-256).
    pub stored_media: Vec<String>,
    /// Media item without a file in the store.
    pub missing_media: String,
}

/// 2026-03-01T08:00:00Z in milliseconds.
pub const T0: i64 = 1_772_352_000_000;

const CHAT: &str = r#"schema: 1
id: android/org.example.chat/messages
version: 2
title: Example Chat – Nachrichten
status: tested
app: { package: org.example.chat, name: Example Chat, versions: ["4.2.0"] }
platform: android
category: messaging
source:
  kind: sqlite
  path_glob: "data/data/org.example.chat/databases/chat.db"
  query: "SELECT m._id AS id, m.ts, c.title AS chat, m.sender, m.body, m.from_me, m.attachment FROM messages m JOIN chats c ON c._id = m.chat_id"
fields:
  id:         { from: id, type: string, key: true }
  timestamp:  { from: ts, type: datetime, format: unix_ms, tz: utc, label: Zeit }
  chat:       { from: chat, type: string, label: Konversation }
  sender:     { from: sender, type: string, label: Absender }
  body:       { from: body, type: string, label: Nachricht }
  outgoing:   { from: from_me, type: boolean, label: Ausgehend }
  attachment: { from: attachment, type: media_ref, nullable: true, label: Anhang }
views:
  chat: { thread: chat, sender: sender, body: body, time: timestamp, direction: outgoing, media: attachment }
  timeline: [timestamp]
fixtures: [fixtures/org.example.chat/4.2.0/chat.db]
ground_truth: [truth/org.example.chat/4.2.0/truth.jsonl]
"#;

const GALLERY: &str = r#"schema: 1
id: android/org.example.gallery/photos
version: 1
title: Kamera-Fotos
app: { package: org.example.gallery, versions: ["1.0"] }
platform: android
category: media
source:
  kind: sqlite
  path_glob: "data/data/org.example.gallery/databases/media.db"
  query: "SELECT _id AS id, taken, path, caption FROM photos"
fields:
  id:      { from: id, type: string, key: true }
  taken:   { from: taken, type: datetime, format: unix_s, tz: utc, label: Aufgenommen }
  file:    { from: path, type: media_ref, label: Datei }
  caption: { from: caption, type: string, nullable: true, label: Beschriftung }
views:
  gallery: { media: file, time: taken }
fixtures: [fixtures/org.example.gallery/1.0/media.db]
ground_truth: [truth/org.example.gallery/1.0/truth.jsonl]
"#;

const VISITS: &str = r#"schema: 1
id: android/org.example.maps/visits
version: 1
title: Besuchte Orte
app: { package: org.example.maps, versions: ["7.1"] }
platform: android
category: location
source:
  kind: json
  path_glob: "data/data/org.example.maps/files/visits.json"
  path: "$.visits[*]"
fields:
  id:       { from: id, type: string, key: true }
  arrived:  { from: start, type: datetime, format: iso8601, tz: utc, label: Ankunft }
  departed: { from: end, type: datetime, format: iso8601, tz: utc, nullable: true, label: Abfahrt }
  place:    { from: name, type: string, label: Ort }
  lat:      { from: lat, type: float, label: Breite }
  lon:      { from: lon, type: float, label: Länge }
views:
  map: { lat: lat, lon: lon, time: arrived, label: place }
  timeline: [arrived, departed]
fixtures: [fixtures/org.example.maps/7.1/visits.json]
ground_truth: [truth/org.example.maps/7.1/truth.jsonl]
"#;

const HISTORY: &str = r#"schema: 1
id: android/org.example.browser/history
version: 3
title: Browser-Verlauf
app: { package: org.example.browser, versions: ["120.0"] }
platform: android
category: browser_history
source:
  kind: sqlite
  path_glob: "data/data/org.example.browser/app_browser/Default/History"
  query: "SELECT id, last_visit_time, url, title, visit_count FROM urls"
fields:
  id:          { from: id, type: string, key: true }
  visited:     { from: last_visit_time, type: datetime, format: webkit_us, tz: utc, label: Besucht }
  url:         { from: url, type: string, label: URL }
  title:       { from: title, type: string, nullable: true, label: Titel }
  visit_count: { from: visit_count, type: integer, label: Aufrufe }
fixtures: [fixtures/org.example.browser/120.0/History]
ground_truth: [truth/org.example.browser/120.0/truth.jsonl]
"#;

const NOTES: &str = r#"schema: 1
id: android/org.example.notes/notes
version: 1
title: Notizen (Seed)
status: seed
app: { package: org.example.notes, versions: [] }
platform: android
category: notes
source:
  kind: sqlite
  path_glob: "data/data/org.example.notes/databases/notes.db"
  query: "SELECT _id AS id, created, text FROM notes"
fields:
  id:      { from: id, type: string, key: true }
  created: { from: created, type: datetime, format: unix_ms, tz: utc, label: Erstellt }
  text:    { from: text, type: string, label: Text }
derived_from:
  - { project: example-parsers, url: "https://example.org/parsers", license: MIT, what: query and column mapping }
seeded_at: "2026-10-01"
fixtures: [fixtures/org.example.notes/1/notes.db]
ground_truth: [truth/org.example.notes/1/truth.jsonl]
"#;

fn iso(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3600,
        rem / 60 % 60,
        rem % 60,
        ms.rem_euclid(1000)
    )
}

fn crc32(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
        c ^= u32::from(b);
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
    }
    !c
}

/// Small RGB PNG (uncompressed deflate), deterministic from `seed`.
pub fn png(seed: u8, w: u32, h: u32) -> Vec<u8> {
    let mut raw = vec![];
    for y in 0..h {
        raw.push(0u8);
        for x in 0..w {
            let r = ((x * 255 / w) as u8).wrapping_add(seed.wrapping_mul(53));
            let g = ((y * 255 / h) as u8).wrapping_add(seed.wrapping_mul(97));
            let b = if (x / 8 + y / 8) % 2 == 0 {
                40u8.wrapping_add(seed.wrapping_mul(31))
            } else {
                220
            };
            raw.extend_from_slice(&[r, g, b]);
        }
    }
    let mut z = vec![0x78, 0x01];
    let chunks: Vec<&[u8]> = raw.chunks(65_535).collect();
    for (i, c) in chunks.iter().enumerate() {
        z.push(u8::from(i + 1 == chunks.len()));
        let len = c.len() as u16;
        z.extend_from_slice(&len.to_le_bytes());
        z.extend_from_slice(&(!len).to_le_bytes());
        z.extend_from_slice(c);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &x in &raw {
        a = (a + u32::from(x)) % 65_521;
        b = (b + a) % 65_521;
    }
    z.extend_from_slice(&((b << 16) | a).to_be_bytes());
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut chunk = |kind: &[u8], data: &[u8]| {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let mut c = kind.to_vec();
        c.extend_from_slice(data);
        out.extend_from_slice(&c);
        out.extend_from_slice(&crc32(&c).to_be_bytes());
    };
    let mut ihdr = vec![];
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(b"IHDR", &ihdr);
    chunk(b"IDAT", &z);
    chunk(b"IEND", &[]);
    out
}

fn md5_hex(data: &[u8]) -> String {
    use md5::{Digest, Md5};
    flown6_catalog::hex(&Md5::digest(data))
}

fn source(w: &CaseWriter, path: &str, size: u64, mtime: i64) -> i64 {
    let content = format!("demo:{path}");
    w.add_source_file(&SourceFileRow {
        path: path.into(),
        size,
        sha256: flown6_catalog::sha256_hex(content.as_bytes()),
        md5: md5_hex(content.as_bytes()),
        sha1: None,
        mtime: Some(mtime),
        ctime: Some(mtime),
        atime: None,
        btime: None,
        inode: Some(format!("{}", 1000 + path.len())),
        local_times: None,
        ..Default::default()
    })
    .expect("source file")
}

const PEOPLE: [&str; 4] = [
    "Quill Brightwater",
    "Zephyrine Moss",
    "Tobble Fenwick",
    "Orla Quenby",
];
const CHATS: [&str; 3] = [
    "Bergtour Planung",
    "Zephyrine Moss",
    "Werkstatt +999 555 0142",
];
const PLACES: [&str; 6] = [
    "Mühle am Bach",
    "Nordtor",
    "Leuchtturm",
    "Markt der Weber",
    "Fährhaus",
    "Sternwarte",
];

/// Writes the demo case file to `path` (media store next to it: `<stem>.media/`).
pub fn build(path: &Path) -> Demo {
    let descs: Vec<(&str, flown6_catalog::Description)> = [CHAT, GALLERY, VISITS, HISTORY, NOTES]
        .iter()
        .map(|y| (*y, flown6_catalog::parse_yaml(y).expect("demo yaml")))
        .collect();
    let w = CaseWriter::create(path).expect("create");
    for (k, v) in [
        ("engine_version", "demo-0.1.0"),
        ("catalog_commit", "demo"),
        (
            "image_hash",
            "4d7c1a9e0f3b2a6c8e5d7f9a1b3c5e7f9a2b4c6d8e0f1a3b5c7d9e1f3a5b7c9d",
        ),
        ("image_kind", "directory"),
        ("created_at", "2026-10-28T00:00:00Z"),
    ] {
        w.set_meta(k, v).expect("meta");
    }
    for (yaml, d) in &descs {
        w.add_description(
            &d.id,
            d.version,
            &flown6_catalog::sha256_hex(yaml.as_bytes()),
            yaml,
        )
        .expect("desc");
    }
    let store = flown6_case::store::default_store(path);

    // Gallery: 8 photos as real PNGs in the media store, one missing from the store.
    let gal_db = source(
        &w,
        "data/data/org.example.gallery/databases/media.db",
        40_960,
        T0 / 1000,
    );
    let mut stored = vec![];
    let mut missing = String::new();
    let mut photo_shas = vec![];
    for i in 0..8u8 {
        let img = png(i, 48 + u32::from(i) * 8, 40 + u32::from(i) * 4);
        let sha = flown6_catalog::sha256_hex(&img);
        let file_path = format!(
            "media/0/DCIM/Camera/IMG_2026030{}_{:04}.png",
            1 + i / 3,
            100 + u32::from(i)
        );
        let sf = source(
            &w,
            &file_path,
            img.len() as u64,
            T0 / 1000 + i64::from(i) * 3600,
        );
        w.add_media(&MediaRow {
            sha256: sha.clone(),
            md5: md5_hex(&img),
            sha1: None,
            mime: Some("image/png".into()),
            size: img.len() as u64,
            source_file_id: Some(sf),
            offset: None,
            length: None,
            thumb: flown6_case::thumb::make_thumb(&img),
            perceptual: flown6_case::pdq::from_bytes(&img),
        })
        .expect("media");
        if i == 7 {
            missing = sha.clone();
        } else {
            let p = flown6_case::store::media_path(&store, &sha).expect("sha");
            std::fs::create_dir_all(p.parent().expect("parent")).expect("store dir");
            std::fs::write(&p, &img).expect("store file");
            stored.push(sha.clone());
        }
        let taken = T0 + i64::from(i) * 5_400_000;
        let data = serde_json::json!({
            "id": format!("{}", 500 + u32::from(i)),
            "taken": iso(taken),
            "file": file_path,
            "caption": if i % 2 == 0 { serde_json::Value::String(format!("{} bei Sonnenaufgang", PLACES[usize::from(i) % PLACES.len()])) } else { serde_json::Value::Null },
        });
        let id = w
            .add_artifact(&ArtifactRow {
                description_id: "android/org.example.gallery/photos".into(),
                source_file_id: gal_db,
                source_ref: format!("rowid:{}", 500 + u32::from(i)),
                ts: Some(taken * 1_000_000),
                data: data.to_string(),
                error: None,
                time_raw: Some(
                    serde_json::json!({ "taken": (taken - 978_307_200_000) as f64 / 1000.0 })
                        .to_string(),
                ),
                raw_values: None,
                origin: None,
                ..Default::default()
            })
            .expect("photo");
        w.link_media_via(id, &sha, "file", Some((MediaMatch::Exact, 1)))
            .expect("link");
        photo_shas.push(sha);
    }

    // Chat: 3 conversations, 42 messages, some with an attachment.
    let chat_db = source(
        &w,
        "data/data/org.example.chat/databases/chat.db",
        122_880,
        T0 / 1000 + 86_400 * 9,
    );
    let lines = [
        "Treffen wir uns morgen am Nordtor?",
        "Ja, gegen acht. Ich bringe die Karte mit.",
        "Hast du die Seile schon geprüft?",
        "Alles bereit, nur der Proviant fehlt noch.",
        "Schreib mir an quill@example.org, falls sich etwas ändert.",
        "Die Fähre fährt erst um zehn.",
        "Dann nehmen wir den Umweg über die Mühle.",
    ];
    for n in 0..42u32 {
        let thread = CHATS[(n % 3) as usize];
        let outgoing = n % 2 == 0;
        let sender = if outgoing {
            PEOPLE[0]
        } else {
            PEOPLE[1 + (n % 3) as usize]
        };
        let ts = T0 + i64::from(n) * 2_700_000 + i64::from(n % 5) * 61_000;
        let attach = (n % 7 == 3).then(|| photo_shas[(n as usize / 7) % 6].clone());
        let data = serde_json::json!({
            "id": format!("{}", 9000 + n),
            "timestamp": iso(ts),
            "chat": thread,
            "sender": sender,
            "body": lines[(n as usize) % lines.len()],
            "outgoing": outgoing,
            "attachment": attach.as_ref().map(|_| format!("Media/IMG_{:04}.png", 100 + n)),
        });
        let id = w
            .add_artifact(&ArtifactRow {
                description_id: "android/org.example.chat/messages".into(),
                source_file_id: chat_db,
                source_ref: format!("rowid:{}", 9000 + n),
                ts: Some(ts * 1_000_000),
                data: data.to_string(),
                error: None,
                time_raw: Some(serde_json::json!({ "timestamp": ts }).to_string()),
                raw_values: None,
                origin: None,
                ..Default::default()
            })
            .expect("msg");
        if let Some(sha) = attach {
            w.link_media_via(id, &sha, "attachment", Some((MediaMatch::Name, 3)))
                .expect("link");
        }
    }

    // Map: 24 visits in the test rectangle, two time fields.
    let visits = source(
        &w,
        "data/data/org.example.maps/files/visits.json",
        9_216,
        T0 / 1000 + 86_400 * 3,
    );
    for n in 0..24u32 {
        let arrived = T0 + i64::from(n) * 10_800_000;
        let lat = 0.12 + f64::from((n * 37) % 70) / 100.0;
        let lon = 0.08 + f64::from((n * 53) % 80) / 100.0;
        let data = serde_json::json!({
            "id": format!("v{n}"),
            "arrived": iso(arrived),
            "departed": if n % 4 == 3 { serde_json::Value::Null } else { serde_json::Value::String(iso(arrived + 2_400_000)) },
            "place": PLACES[(n as usize) % PLACES.len()],
            "lat": (lat * 1e6).round() / 1e6,
            "lon": (lon * 1e6).round() / 1e6,
        });
        w.add_artifact(&ArtifactRow {
            description_id: "android/org.example.maps/visits".into(),
            source_file_id: visits,
            source_ref: format!("$.visits[{n}]"),
            ts: Some(arrived * 1_000_000),
            data: data.to_string(),
            error: None,
            time_raw: None,
            raw_values: None,
            origin: None,
            ..Default::default()
        })
        .expect("visit");
    }

    // Browser history: 30 entries, one with a conversion error.
    let hist = source(
        &w,
        "data/data/org.example.browser/app_browser/Default/History",
        155_648,
        T0 / 1000 + 86_400 * 2,
    );
    let sites = [
        "wetter",
        "faehrplan",
        "seilkunde",
        "rezepte/proviant",
        "sternkarten",
    ];
    for n in 0..30u32 {
        let visited = T0 + 3_600_000 + i64::from(n) * 4_200_000;
        let error =
            (n == 17).then(|| "visited: Wert 0 ist kein gültiger webkit_us-Zeitpunkt".to_string());
        let data = serde_json::json!({
            "id": format!("{}", 300 + n),
            "visited": if error.is_some() { serde_json::Value::Null } else { serde_json::Value::String(iso(visited)) },
            "url": format!("https://www.example.org/{}?seite={}", sites[(n as usize) % sites.len()], n),
            "title": format!("Example – {}", sites[(n as usize) % sites.len()]),
            "visit_count": 1 + n % 4,
        });
        w.add_artifact(&ArtifactRow {
            description_id: "android/org.example.browser/history".into(),
            source_file_id: hist,
            // Every seventh entry comes from an earlier WAL state: deleted (Q3).
            source_ref: if n % 7 == 3 {
                format!("recovered:wal{}:rowid:{}", 1 + n % 3, 300 + n)
            } else {
                format!("rowid:{}", 300 + n)
            },
            ts: error.is_none().then_some(visited * 1_000_000),
            data: data.to_string(),
            error,
            time_raw: None,
            raw_values: None,
            origin: None,
            ..Default::default()
        })
        .expect("history");
    }

    // Seed: notes
    let notes = source(
        &w,
        "data/data/org.example.notes/databases/notes.db",
        20_480,
        T0 / 1000,
    );
    for n in 0..5u32 {
        let created = T0 - 86_400_000 + i64::from(n) * 7_200_000;
        let data = serde_json::json!({
            "id": format!("{}", 40 + n),
            "created": iso(created),
            "text": format!("Einkaufsliste {}: Seil, Laterne, Karte (Rückfragen an +999 555 01{:02})", n + 1, n),
        });
        w.add_artifact(&ArtifactRow {
            description_id: "android/org.example.notes/notes".into(),
            source_file_id: notes,
            source_ref: format!("rowid:{}", 40 + n),
            ts: Some(created * 1_000_000),
            data: data.to_string(),
            error: None,
            time_raw: Some(
                serde_json::json!({ "created": iso(created).replace('T', " ").replace('Z', "") })
                    .to_string(),
            ),
            raw_values: None,
            origin: None,
            ..Default::default()
        })
        .expect("note");
    }

    let refs: Vec<&flown6_catalog::Description> = descs.iter().map(|(_, d)| d).collect();
    w.finish(&refs).expect("finish");
    Demo {
        case: path.to_path_buf(),
        store,
        stored_media: stored,
        missing_media: missing,
    }
}
