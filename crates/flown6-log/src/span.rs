//! Spans: the position of an event in the tree run → volume → artifact → file (ADR 0090 §4).
//!
//! Spans live on a thread-local stack. Work handed to another thread takes the stack along with
//! [`current_spans`] and [`enter_spans`].

use crate::class::{Class, Classified, Field};
use crate::code::{Level, codes};
use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// A span on the stack of a thread.
#[derive(Clone, Debug, PartialEq)]
pub struct SpanRec {
    pub name: &'static str,
    pub id: u64,
    pub fields: Vec<Field>,
}

impl SpanRec {
    pub(crate) fn filtered(&self, max: Class) -> SpanRec {
        SpanRec {
            name: self.name,
            id: self.id,
            fields: self
                .fields
                .iter()
                .filter(|f| f.class <= max)
                .cloned()
                .collect(),
        }
    }

    pub fn to_json(&self) -> serde_json::Value {
        let mut m = serde_json::Map::new();
        m.insert("name".into(), self.name.into());
        m.insert("id".into(), self.id.into());
        for f in &self.fields {
            m.insert(f.name.into(), f.value.to_json());
        }
        serde_json::Value::Object(m)
    }
}

thread_local! {
    static STACK: RefCell<Vec<SpanRec>> = const { RefCell::new(Vec::new()) };
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Builder of a span: `Span::new("artifact").field("id", tech(id)).enter()`.
#[derive(Debug)]
pub struct Span {
    rec: SpanRec,
    timed: bool,
}

impl Span {
    pub fn new(name: &'static str) -> Self {
        Span {
            rec: SpanRec {
                name,
                id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
                fields: Vec::new(),
            },
            timed: false,
        }
    }

    pub fn field(mut self, name: &'static str, v: Classified) -> Self {
        self.rec.fields.push(Field::new(name, v));
        self
    }

    /// Emits `log.span_end` with the duration (debug level) when the span ends.
    pub fn timed(mut self) -> Self {
        self.timed = true;
        self
    }

    /// Pushes the span; it ends when the guard is dropped.
    pub fn enter(self) -> SpanGuard {
        let id = self.rec.id;
        let name = self.rec.name;
        STACK.with(|s| s.borrow_mut().push(self.rec));
        SpanGuard {
            id,
            name,
            start: self.timed.then(Instant::now),
            restore: None,
        }
    }
}

/// Ends its span when dropped.
#[derive(Debug)]
pub struct SpanGuard {
    id: u64,
    name: &'static str,
    start: Option<Instant>,
    /// For [`enter_spans`]: the stack to put back.
    restore: Option<Vec<SpanRec>>,
}

impl Drop for SpanGuard {
    fn drop(&mut self) {
        if let Some(start) = self.start {
            crate::event!(
                Level::Debug,
                codes::SPAN_END,
                span = crate::tech(self.name),
                ms = crate::tech(start.elapsed())
            );
        }
        if let Some(prev) = self.restore.take() {
            STACK.with(|s| *s.borrow_mut() = prev);
            return;
        }
        STACK.with(|s| {
            let mut s = s.borrow_mut();
            if let Some(i) = s.iter().rposition(|r| r.id == self.id) {
                s.truncate(i);
            }
        });
    }
}

/// The spans of this thread (outermost first), to hand to another thread.
pub fn current_spans() -> Vec<SpanRec> {
    STACK.with(|s| s.borrow().clone())
}

/// Replaces this thread's spans with `spans` (from another thread) until the guard is dropped.
pub fn enter_spans(spans: Vec<SpanRec>) -> SpanGuard {
    let prev = STACK.with(|s| std::mem::replace(&mut *s.borrow_mut(), spans));
    SpanGuard {
        id: 0,
        name: "",
        start: None,
        restore: Some(prev),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tech;

    #[test]
    fn nested_spans_unwind() {
        let a = Span::new("run").field("n", tech(1u32)).enter();
        {
            let _b = Span::new("artifact").enter();
            assert_eq!(current_spans().len(), 2);
        }
        assert_eq!(current_spans().len(), 1);
        drop(a);
        assert!(current_spans().is_empty());
    }

    #[test]
    fn spans_move_between_threads() {
        let _a = Span::new("run").enter();
        let spans = current_spans();
        std::thread::spawn(move || {
            let _g = enter_spans(spans);
            assert_eq!(current_spans()[0].name, "run");
        })
        .join()
        .expect("thread");
    }
}
