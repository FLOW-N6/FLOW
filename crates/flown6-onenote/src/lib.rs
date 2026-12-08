//! OneNote sections (`.one`) and notebook tables of contents (`.onetoc2`), ADR 0092.
//!
//! Reads the revision store file format (MS-ONESTORE) and the OneNote data structures in it
//! (MS-ONE) into one plain model – pages with title, times, authors, text in page order, links,
//! embedded files and text that only earlier revisions still hold – for the engine (records),
//! the image layer (embedded files as files) and the viewer. Nothing here writes or panics on
//! malformed input: what cannot be read is a warning in [`Document::warnings`].
//!
//! Sources: Microsoft Open Specifications [MS-ONESTORE] and [MS-ONE] (Open Specifications
//! Promise). Not supported: the alternative packaging (MS-FSSHTTPB, sections synchronised through
//! SharePoint/OneDrive caches) and encrypted (password-protected) sections, which are reported as
//! such.

pub mod build;
pub mod bytes;
pub mod diag;
pub mod doc;
pub mod props;
pub mod space;
pub mod store;

pub use bytes::{ExGuid, Guid};
pub use doc::{Document, EmbeddedFile, Page, Paragraph, Storage, TocEntry, parse};

/// Kind and whether it is the alternative packaging, from the first 64 bytes of a file.
pub fn detect(head: &[u8]) -> Option<(Kind, bool)> {
    store::detect(head)
}

/// Section or table of contents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// `.one`
    Section,
    /// `.onetoc2`
    Toc,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("not a OneNote file")]
    NotOneNote,
    #[error("not supported: {0}")]
    Unsupported(&'static str),
    #[error("{0}")]
    Format(String),
}
