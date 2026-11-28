//! Query layer of FLOW Explore (ADR 0081): turns the filter, sort and paging parameters of the
//! viewer's API into SQL over the case file, with what that needs – the case catalog
//! (descriptions, fields, counters), the derived structures of schema 5+ (segments, time counts,
//! duplicates), the carving index, the content hits, the folder filter and the relations analysis
//! (ADR 0030). No HTTP, no state of an open case: `flown6-view` serves it and re-exports the
//! modules under the same names.
//! The HTML export answers the same queries with sql.js (`web/src/adapter/sql.ts`), frozen to
//! the keys classified there.

pub mod carved;
pub mod catalog;
pub mod content_hits;
pub mod derived;
pub mod folders;
pub mod list_sets;
pub mod query;
pub mod relations;
pub mod time;
