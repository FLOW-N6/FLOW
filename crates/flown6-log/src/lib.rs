//! Typed events with data classes (ADR 0090, migration ADR 0091).
//!
//! One event model, several records. Every event has a stable [code](EventCode), an English
//! message (from the code) and [classified fields](class). Events are routed to [sinks](Sink);
//! each sink accepts fields only up to its maximum [`Class`] and drops the rest. The diagnostic
//! log and the ring buffer accept `Technical` at most: case data never reaches them, contents of
//! the evidence have no constructor at all.
//!
//! ```
//! use flown6_log::{info, tech, case, FileNo, CatalogId};
//! mod codes { flown6_log::codes! { PARSED = "example.parsed", "file parsed"; } }
//! info!(codes::PARSED,
//!     file = tech(FileNo(17)),
//!     artifact = tech(CatalogId("ios/x/y".into())),
//!     path = case("/private/var/…/x.db"));
//! ```
//!
//! Library crates never print diagnostics (`clippy.toml`, `disallowed-macros`).

mod class;
mod code;
pub mod console;
mod diag;
pub mod dirs;
mod file;
mod panic;
pub mod report;
mod ring;
mod span;
mod time;

pub use class::{
    CatalogId, Class, Classified, Field, FileNo, HexHash, IoKind, PublicValue, RandomId, SourceLoc,
    TechnicalValue, Value, VolumeNo, case, public, tech,
};
pub use code::{EventCode, Level, codes};
pub use console::{Console, say, say_out};
pub use diag::{Diagnostic, Probe, ReportDiag, ReportNone, report};
pub use file::{DEBUG_UNTIL, DiagFile, FileOptions, enable_debug};
pub use panic::{install_panic_hook, panic_caught, panic_location, record_panic};
pub use ring::{Ring, ring_snapshot};
pub use span::{Span, SpanGuard, SpanRec, current_spans, enter_spans};
pub use time::{now_ms, rfc3339_ms};

use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

/// One event as sinks see it.
#[derive(Debug)]
pub struct Event<'a> {
    pub ts_ms: i64,
    pub level: Level,
    pub code: EventCode,
    pub fields: &'a [Field],
    pub spans: &'a [SpanRec],
}

/// A destination of events.
pub trait Sink: Send + Sync {
    /// Highest class this sink keeps; fields above it are dropped before [`Sink::write`].
    fn max_class(&self) -> Class;
    /// Whether this sink wants the event at all (e.g. the evidence record only its own codes).
    fn accepts(&self, ev: &Event<'_>) -> bool {
        let _ = ev;
        true
    }
    /// Writes the event; `fields` and `spans` are already filtered to [`Sink::max_class`].
    fn write(&self, ev: &Event<'_>);
}

struct Global {
    program: &'static str,
    version: &'static str,
    session: RandomId,
}

static GLOBAL: OnceLock<Global> = OnceLock::new();
static SINKS: RwLock<Vec<Arc<dyn Sink>>> = RwLock::new(Vec::new());
static LEVEL: AtomicU8 = AtomicU8::new(Level::Info as u8);
/// Number of registered sinks with `Class::Case` (records of the evidence or the case).
static RECORD_SINKS: AtomicUsize = AtomicUsize::new(0);

/// Program name set by [`init`] (`flow-process`, `flowN6`, …), `unknown` before.
pub fn program() -> &'static str {
    GLOBAL.get().map(|g| g.program).unwrap_or("unknown")
}

/// Version set by [`init`].
pub fn version() -> &'static str {
    GLOBAL.get().map(|g| g.version).unwrap_or("")
}

/// Random id of this process' session; links diagnostic events of one program start.
pub fn session() -> RandomId {
    GLOBAL.get().map(|g| g.session).unwrap_or(RandomId(0))
}

/// Options of [`init`].
#[derive(Debug, Clone)]
pub struct Options {
    /// Program name: `flow`, `flow-acquire`, `flow-process`, `flow-explore`, `flow-identify`,
    /// `flow-worker`, `flow-node`, `flowN6`, `flown6-hub`.
    pub program: &'static str,
    pub version: &'static str,
    /// Configuration folder; the diagnostic log goes to `<config>/logs/`. `None`: ring buffer only.
    pub config_dir: Option<PathBuf>,
    /// Install the panic hook (programs yes, tests no).
    pub panic_hook: bool,
}

/// What [`init`] set up.
#[derive(Debug, Clone)]
pub struct Initialised {
    /// Folder of the diagnostic log, if it is written.
    pub log_dir: Option<PathBuf>,
}

/// Sets up the diagnostic log (file if possible) and the ring buffer. Call once at the start of a
/// program; later calls only return the folder.
pub fn init(opts: Options) -> Initialised {
    let first = GLOBAL
        .set(Global {
            program: opts.program,
            version: opts.version,
            session: RandomId::new(),
        })
        .is_ok();
    let log_dir = opts.config_dir.as_ref().map(|d| d.join("logs"));
    if !first {
        return Initialised { log_dir };
    }
    add_sink(Arc::new(Ring::global()));
    let mut written = None;
    if let Some(dir) = &log_dir {
        match DiagFile::open(dir, opts.program, FileOptions::default()) {
            Ok(f) => {
                if f.debug_active() {
                    set_level(Level::Debug);
                }
                add_sink(Arc::new(f));
                written = Some(dir.clone());
            }
            Err(e) => {
                event!(
                    Level::Warn,
                    codes::DIR_UNWRITABLE,
                    kind = tech(IoKind(e.kind()))
                );
            }
        }
    }
    if opts.panic_hook {
        install_panic_hook();
    }
    event!(
        Level::Info,
        codes::PROGRAM_START,
        program = tech(opts.program),
        version = tech(opts.version),
        os = public(std::env::consts::OS),
        arch = public(std::env::consts::ARCH)
    );
    Initialised { log_dir: written }
}

/// Registers a sink (records of a job register and remove theirs).
pub fn add_sink(s: Arc<dyn Sink>) {
    if let Ok(mut v) = SINKS.write() {
        if s.max_class() == Class::Case {
            RECORD_SINKS.fetch_add(1, Ordering::Relaxed);
        }
        v.push(s);
    }
}

/// Removes a sink registered with [`add_sink`] (by pointer).
pub fn remove_sink(s: &Arc<dyn Sink>) {
    if let Ok(mut v) = SINKS.write() {
        let before = v.len();
        v.retain(|x| !Arc::ptr_eq(x, s));
        if v.len() < before && s.max_class() == Class::Case {
            RECORD_SINKS.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

/// Lowest level that is still recorded in the diagnostic log.
pub fn set_level(l: Level) {
    LEVEL.store(l as u8, Ordering::Relaxed);
}

pub fn level() -> Level {
    Level::from_u8(LEVEL.load(Ordering::Relaxed))
}

/// Whether events of this level are recorded by the diagnostic log. Records of the evidence
/// receive every event regardless (they are sinks with their own filter); use [`emit`] directly
/// for those.
pub fn enabled(l: Level) -> bool {
    l <= level()
}

/// Sends an event to every sink. Prefer the macros ([`event!`], [`info!`], …).
pub fn emit(level: Level, code: EventCode, fields: &[Field]) {
    let spans = current_spans();
    let ev = Event {
        ts_ms: now_ms(),
        level,
        code,
        fields,
        spans: &spans,
    };
    dispatch(&ev);
}

pub(crate) fn dispatch(ev: &Event<'_>) {
    let Ok(sinks) = SINKS.read() else {
        return;
    };
    let level_ok = enabled(ev.level);
    for s in sinks.iter() {
        // Sinks of the diagnostic layer follow the level; records with `Class::Case` (evidence,
        // audit) get everything they accept.
        if s.max_class() < Class::Case && !level_ok {
            continue;
        }
        if !s.accepts(ev) {
            continue;
        }
        let max = s.max_class();
        if ev.fields.iter().all(|f| f.class <= max)
            && ev
                .spans
                .iter()
                .all(|sp| sp.fields.iter().all(|f| f.class <= max))
        {
            s.write(ev);
            continue;
        }
        let fields: Vec<Field> = ev
            .fields
            .iter()
            .filter(|f| f.class <= max)
            .cloned()
            .collect();
        let spans: Vec<SpanRec> = ev.spans.iter().map(|sp| sp.filtered(max)).collect();
        s.write(&Event {
            ts_ms: ev.ts_ms,
            level: ev.level,
            code: ev.code,
            fields: &fields,
            spans: &spans,
        });
    }
}

/// Renders an event as one JSON object (the line format of the diagnostic log).
pub fn to_json(ev: &Event<'_>) -> serde_json::Value {
    let mut m = serde_json::Map::new();
    m.insert("ts".into(), rfc3339_ms(ev.ts_ms).into());
    m.insert("level".into(), ev.level.as_str().into());
    m.insert("code".into(), ev.code.code.into());
    m.insert("msg".into(), ev.code.message.into());
    m.insert("program".into(), program().into());
    m.insert("version".into(), version().into());
    m.insert("session".into(), session().to_string().into());
    if !ev.fields.is_empty() {
        let mut f = serde_json::Map::new();
        for x in ev.fields {
            f.insert(x.name.into(), x.value.to_json());
        }
        m.insert("fields".into(), f.into());
    }
    if !ev.spans.is_empty() {
        let spans: Vec<serde_json::Value> = ev.spans.iter().map(SpanRec::to_json).collect();
        m.insert("spans".into(), spans.into());
    }
    serde_json::Value::Object(m)
}

/// Event with level and code: `event!(Level::Warn, codes::X, a = tech(1), b = case(p))`.
/// Every value must be wrapped in [`public`], [`tech`] or [`case`]; anything else does not compile.
#[macro_export]
macro_rules! event {
    ($lvl:expr, $code:expr $(, $k:ident = $v:expr)* $(,)?) => {{
        let lvl: $crate::Level = $lvl;
        if $crate::enabled(lvl) || $crate::has_record_sinks() {
            $crate::emit(lvl, $code, &[$($crate::Field::new(stringify!($k), $v)),*]);
        }
    }};
}

/// `error!(codes::X, field = tech(…), …)`
#[macro_export]
macro_rules! error {
    ($code:expr $(, $k:ident = $v:expr)* $(,)?) => { $crate::event!($crate::Level::Error, $code $(, $k = $v)*) };
}

/// `warn!(codes::X, field = tech(…), …)`
#[macro_export]
macro_rules! warn {
    ($code:expr $(, $k:ident = $v:expr)* $(,)?) => { $crate::event!($crate::Level::Warn, $code $(, $k = $v)*) };
}

/// `info!(codes::X, field = tech(…), …)`
#[macro_export]
macro_rules! info {
    ($code:expr $(, $k:ident = $v:expr)* $(,)?) => { $crate::event!($crate::Level::Info, $code $(, $k = $v)*) };
}

/// `debug!(codes::X, field = tech(…), …)`
#[macro_export]
macro_rules! debug {
    ($code:expr $(, $k:ident = $v:expr)* $(,)?) => { $crate::event!($crate::Level::Debug, $code $(, $k = $v)*) };
}

/// Whether a sink with `Class::Case` (a record of the evidence or the case) is registered; such
/// sinks get events of every level.
pub fn has_record_sinks() -> bool {
    RECORD_SINKS.load(Ordering::Relaxed) > 0
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use std::sync::Mutex;

    /// Sink that keeps rendered events (for tests).
    pub struct Collect {
        pub max: Class,
        pub out: Mutex<Vec<serde_json::Value>>,
    }

    impl Sink for Collect {
        fn max_class(&self) -> Class {
            self.max
        }
        fn write(&self, ev: &Event<'_>) {
            if let Ok(mut o) = self.out.lock() {
                o.push(to_json(ev));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::testing::Collect;
    use super::*;
    use std::sync::Mutex;

    mod c {
        crate::codes! { T = "test.t", "test event"; }
    }

    #[test]
    fn case_fields_are_dropped_below_case_class() {
        let diag = Arc::new(Collect {
            max: Class::Technical,
            out: Mutex::new(Vec::new()),
        });
        let rec = Arc::new(Collect {
            max: Class::Case,
            out: Mutex::new(Vec::new()),
        });
        let d: Arc<dyn Sink> = diag.clone();
        let r: Arc<dyn Sink> = rec.clone();
        add_sink(d.clone());
        add_sink(r.clone());
        {
            let _s = Span::new("run").field("image", case("CANARY-span")).enter();
            info!(c::T, n = tech(FileNo(3)), path = case("CANARY-field"));
        }
        remove_sink(&d);
        remove_sink(&r);
        let d = serde_json::to_string(&*diag.out.lock().expect("lock")).expect("json");
        let r = serde_json::to_string(&*rec.out.lock().expect("lock")).expect("json");
        assert!(d.contains("\"n\":3"), "{d}");
        assert!(!d.contains("CANARY"), "{d}");
        assert!(
            r.contains("CANARY-field") && r.contains("CANARY-span"),
            "{r}"
        );
    }
}
