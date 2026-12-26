//! evtx extractor (ADR 0039): one row per event of a Windows event log
//! ([`crate::evtx`]). All chunks of the file are read, including those that the file header of a
//! log that was not closed cleanly does not count yet.
//!
//! Columns: `record_id`, `written` (FILETIME of the write time), `time` (ISO 8601 from
//! `TimeCreated`), `event_id` (number), `provider`, `channel`, `computer`, `level` (number),
//! `user_sid`, `system.<field>` (all fields from `System`, text) and `data.<name>` (values from
//! `EventData`/`UserData`, text; a repeated name gets `_2`, `_3` …), `data` as a whole for
//! `type: json`.
//!
//! `source_ref`: `record:<record_id>`.

use super::shared::Parsed;
use super::{Emit, ExtractCtx, ExtractError, Extractor, Row, read_all};
use crate::evtx::Event;
use crate::value::Value;
use flown6_catalog::Source;
use flown6_image::ReadSeek;
use indexmap::IndexMap;

pub struct EvtxExtractor;

/// Largest EVTX file that is read (logs are usually 1–100 MiB): loaded whole, so the in-memory
/// limit of [`read_all`] applies.
const MAX_EVTX: u64 = super::MAX_IN_MEMORY;

fn map(pairs: &[(String, String)]) -> Value {
    let mut m = IndexMap::with_capacity(pairs.len());
    for (k, v) in pairs {
        let mut name = k.clone();
        let mut n = 1;
        // Lists in `UserData` repeat their element name; past the limit of a crafted event the
        // rest is dropped.
        while m.contains_key(&name) && n < 1000 {
            n += 1;
            name = format!("{k}_{n}");
        }
        m.entry(name).or_insert_with(|| Value::Text(v.clone()));
    }
    Value::Map(m)
}

impl Extractor for EvtxExtractor {
    fn rows(
        &self,
        file: &mut dyn ReadSeek,
        spec: &Source,
        ctx: &ExtractCtx<'_>,
        emit: &mut Emit<'_>,
    ) -> Result<(), ExtractError> {
        if ctx.entry.size > MAX_EVTX {
            return Err(ExtractError::TooLarge {
                kind: "evtx",
                size: ctx.entry.size,
                limit: MAX_EVTX,
            });
        }
        let wanted = Wanted::new(spec);
        // Several descriptions read the same file (Security.evtx: nine): read once and share the
        // events as long as they fit into the budget ([`super::shared`]).
        let mut kept: Option<Vec<u8>> = None;
        let shared = match ctx.shared {
            Some(cache) => cache.get(&ctx.entry.path, "", |room| {
                let Some(data) = read(file, ctx)? else {
                    return Ok(Parsed::Share(Log::default()));
                };
                let mut events = Vec::new();
                let mut full = false;
                let scan = crate::evtx::events_until(&data, &mut |ev| {
                    full = !room.grow(event_bytes(&ev));
                    if !full {
                        events.push(ev);
                    }
                    !full
                });
                if full {
                    // Too large to hold: this job and the remaining ones read as a stream.
                    kept = Some(data);
                    return Ok(Parsed::Decline);
                }
                let log = Log {
                    events,
                    scan: Some(scan),
                };
                // Cut off by the budget: applies to this job only.
                Ok::<_, ExtractError>(if scan.exceeded.is_some() {
                    Parsed::Private(log)
                } else {
                    Parsed::Share(log)
                })
            })?,
            None => None,
        };
        let scan = match shared {
            Some(log) => {
                for (i, ev) in log.events.iter().enumerate() {
                    if wanted.matches(ev) {
                        emit(row(ev, i))?;
                    }
                }
                log.scan
            }
            None => {
                let data = match kept {
                    Some(d) => d,
                    None => match read(file, ctx)? {
                        Some(d) => d,
                        None => return Ok(()),
                    },
                };
                let mut result = Ok(());
                let mut i = 0usize;
                let scan = crate::evtx::events_until(&data, &mut |ev| {
                    if wanted.matches(&ev) {
                        result = emit(row(&ev, i));
                    }
                    i += 1;
                    result.is_ok()
                });
                result?;
                Some(scan)
            }
        };
        if let Some(s) = scan {
            let mut report = ctx.report.borrow_mut();
            if s.bad_chunks > 0 {
                report.note(format!(
                    "EVTX: {} damaged chunk(s), events in them are missing",
                    s.bad_chunks
                ));
            }
            if s.partial > 0 {
                report.note(format!(
                    "EVTX: {} event(s) with embedded data that is not readable, their fields are incomplete",
                    s.partial
                ));
            }
        }
        match scan {
            Some(crate::evtx::Scan {
                exceeded: Some(e), ..
            }) => Err(ExtractError::format(
                "evtx",
                format!("{} (events up to that point delivered)", e.message()),
            )),
            Some(crate::evtx::Scan { bad, .. }) if bad > 0 => Err(ExtractError::format(
                "evtx",
                format!("{bad} events not readable (remaining ones delivered)"),
            )),
            _ => Ok(()),
        }
    }
}

/// `source.where` on the header columns of an event, checked before the row is built: most
/// descriptions want few event IDs, and building a row with all fields for every other event
/// only for the filter afterwards ([`super::Decoding`]) to discard it
/// was most of the work. The result is the same: the filter afterwards still applies, and
/// `index` counts all events.
struct Wanted(Vec<(Column, regex::Regex)>);

enum Column {
    /// Number from `System` (`event_id`, `level`): if it is missing or not a number, nothing matches.
    Number(&'static str),
    /// Text from `System`; if it is missing, nothing matches.
    Text(&'static str),
}

impl Wanted {
    fn new(spec: &Source) -> Wanted {
        // `files` and `decode` can change columns before the filter: then do not check in advance
        // (`decode` for `item…` only applies to the individual rows of `records`).
        let untouched = spec.files.is_empty()
            && spec
                .decode
                .keys()
                .all(|k| k == "item" || k.starts_with("item_") || k.starts_with("item."));
        if !untouched {
            return Wanted(Vec::new());
        }
        Wanted(
            spec.where_
                .iter()
                .filter_map(|(col, re)| {
                    let column = match col.as_str() {
                        "event_id" => Column::Number("EventID"),
                        "level" => Column::Number("Level"),
                        "time" => Column::Text("TimeCreated"),
                        "provider" => Column::Text("Provider"),
                        "channel" => Column::Text("Channel"),
                        "computer" => Column::Text("Computer"),
                        "user_sid" => Column::Text("UserID"),
                        _ => return None,
                    };
                    Some((column, regex::Regex::new(re).ok()?))
                })
                .collect(),
        )
    }

    /// Like `matches_filter` on the finished row ([`row`]).
    fn matches(&self, ev: &Event) -> bool {
        let sys = |k: &str| {
            ev.system
                .iter()
                .find(|(n, _)| n == k)
                .map(|(_, v)| v.as_str())
        };
        self.0.iter().all(|(column, re)| match column {
            Column::Number(k) => sys(k)
                .and_then(|v| v.trim().parse::<i64>().ok())
                .is_some_and(|n| re.is_match(&n.to_string())),
            Column::Text(k) => sys(k).is_some_and(|t| re.is_match(t)),
        })
    }
}

/// The events of a file, for all descriptions that read it.
#[derive(Default)]
struct Log {
    events: Vec<Event>,
    /// `None`: empty file (nothing to read, not an error).
    scan: Option<crate::evtx::Scan>,
}

/// Reads the file; `None`: empty (e.g. deleted file without content) or only zeros (content no
/// longer there), nothing to read.
fn read(file: &mut dyn ReadSeek, ctx: &ExtractCtx<'_>) -> Result<Option<Vec<u8>>, ExtractError> {
    let data = read_all(file, "evtx", ctx.entry.size)?;
    if data.iter().all(|&b| b == 0) {
        return Ok(None);
    }
    if !crate::evtx::is_evtx(&data) {
        return Err(ExtractError::format("evtx", "not an EVTX file"));
    }
    Ok(Some(data))
}

/// Estimated memory footprint of a held event.
fn event_bytes(ev: &Event) -> u64 {
    let pairs = |p: &[(String, String)]| -> usize {
        // Two `String`s (24 bytes each) and their two allocations.
        p.iter().map(|(k, v)| 96 + k.len() + v.len()).sum::<usize>()
    };
    (64 + pairs(&ev.system) + pairs(&ev.data)) as u64
}

fn row(ev: &Event, i: usize) -> Row {
    let sys = |k: &str| {
        ev.system
            .iter()
            .find(|(n, _)| n == k)
            .map(|(_, v)| v.clone())
    };
    let num = |k: &str| sys(k).and_then(|v| v.trim().parse::<i64>().ok());
    let text = |k: &str| sys(k).map_or(Value::Null, Value::Text);
    let mut m = IndexMap::new();
    m.insert("record_id".to_string(), Value::Int(ev.record_id as i64));
    m.insert("written".to_string(), Value::Int(ev.written as i64));
    m.insert("time".to_string(), text("TimeCreated"));
    m.insert(
        "event_id".to_string(),
        num("EventID").map_or(Value::Null, Value::Int),
    );
    m.insert("provider".to_string(), text("Provider"));
    m.insert("channel".to_string(), text("Channel"));
    m.insert("computer".to_string(), text("Computer"));
    m.insert(
        "level".to_string(),
        num("Level").map_or(Value::Null, Value::Int),
    );
    m.insert("user_sid".to_string(), text("UserID"));
    m.insert("system".to_string(), map(&ev.system));
    m.insert("data".to_string(), map(&ev.data));
    Row {
        source_ref: format!("record:{}", ev.record_id),
        node: Value::Map(m),
        key: None,
        index: Some(i),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The filter before building the row yields exactly the rows (content, `source_ref`, `index`)
    /// that the filter afterwards selects from all rows.
    #[test]
    fn where_before_building_rows_selects_the_same_rows() {
        let dir = tempfile::tempdir().expect("dir");
        let seed = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(
            "../../catalog/fixtures/Microsoft.Windows.EventLog/seed/Windows/System32/winevt/Logs",
        );
        for name in ["Security.evtx", "System.evtx"] {
            std::fs::copy(seed.join(name), dir.path().join(name)).expect("copy");
        }
        let img = flown6_image::open_image(dir.path()).expect("img");
        let rows = |name: &str, yaml: &str| -> Vec<Row> {
            let spec: Source = serde_yaml::from_str(yaml).expect("spec");
            let entry = img.entry(name).expect("entry").clone();
            let ctx = ExtractCtx {
                image: img.as_ref(),
                entry: &entry,
                catalog_root: dir.path(),
                sqlite_copies: None,
                shared: None,
                row_reads: None,
                variant: Default::default(),
                keychain: None,
                only_ref: None,
                key_column: None,
                report: Default::default(),
            };
            let mut f = img.open(name).expect("open");
            let mut out = Vec::new();
            super::super::for_kind(spec.kind)
                .rows(&mut *f, &spec, &ctx, &mut |r| {
                    out.push(r);
                    Ok(())
                })
                .expect("rows");
            out
        };
        let mut selected = 0;
        for name in ["Security.evtx", "System.evtx"] {
            let all = rows(name, "kind: evtx\npath_glob: x");
            assert!(all.len() > 3, "{name}");
            for filters in [
                vec![("event_id", "^(4624|4625|7045)$")],
                vec![
                    ("provider", "Security|Service"),
                    ("event_id", "^(4688|7045)$"),
                ],
                vec![("level", "^[04]$")],
                vec![("channel", "^Sec")],
                vec![("computer", "LANTERN"), ("time", "^2026-10-19T08")],
                vec![("user_sid", "^S-1-5")],
                vec![("event_id", "^$")],
            ] {
                let yaml = format!(
                    "kind: evtx\npath_glob: x\nwhere: {{ {} }}",
                    filters
                        .iter()
                        .map(|(k, re)| format!("{k}: '{re}'"))
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                let res: Vec<(&str, regex::Regex)> = filters
                    .iter()
                    .map(|(k, re)| (*k, regex::Regex::new(re).expect("re")))
                    .collect();
                let expected: Vec<&Row> = all
                    .iter()
                    .filter(|r| {
                        res.iter()
                            .all(|(k, re)| super::super::matches_filter(r, k, re))
                    })
                    .collect();
                let got = rows(name, &yaml);
                assert_eq!(got.len(), expected.len(), "{name} {yaml}");
                for (g, e) in got.iter().zip(&expected) {
                    assert_eq!(
                        (&g.source_ref, &g.node, g.index),
                        (&e.source_ref, &e.node, e.index),
                        "{name} {yaml}"
                    );
                }
                selected += got.len();
            }
        }
        assert!(selected > 0);
    }
}
