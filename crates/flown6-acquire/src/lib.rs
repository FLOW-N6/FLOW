//! Create disk images (ADR 0021): E01 (EWF1), AFF4 (Standard v1.0) and raw
//! (also split), with MD5/SHA-1/SHA-256 during acquisition, verification afterwards and
//! automatic repair for damaged disks.
//!
//! Flow ([`acquire`]): read the source sequentially → hashes → writer. Read errors raise the
//! repair level automatically ([`rescue`]): sector by sector with retries; on severe damage
//! a rescue with a map file (ddrescue-compatible, resumable) that skips damaged zones and in
//! further passes trims, scrapes and retries. Container formats are written via a
//! raw intermediate image that is converted at the end. Unreadable sectors are filled with zeros
//! and recorded in the image (E01 `error2`, AFF4 map ranges to `aff4:Zero` with `aff4:PartialRecovery`) and in the report.
//!
//! Sources are only read. All formats are own pure-Rust implementations (ADR 0002);
//! every result is cross-checked with the readers from `flown6-image`.

#[cfg(windows)]
mod ads;
pub mod aff4;
pub mod browse;
pub mod crypt;
pub mod diag;
#[cfg(any(target_os = "macos", test))]
mod diskutil;
pub mod ewf;
pub mod hash;
pub mod job;
pub mod live;
pub mod logical;
pub mod map;
pub mod preview;
pub mod raw;
pub mod report;
pub mod rescue;
pub mod reverify;
pub mod source;
pub mod util;
pub mod volatile;
pub mod writeblock;

pub use crypt::Decrypt;
pub use hash::{Digests, HashSet};
pub use job::{Event, Options, acquire, acquire_from, free_space, verify_image, verify_raw_image};
pub use report::Report;
pub use source::{Device, Source, SourceInfo, Storage, list_devices, list_storage, open_source};

use serde::{Deserialize, Serialize};
use std::io;
use std::path::PathBuf;

/// Target format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    E01,
    Aff4,
    Raw,
}

impl Format {
    pub fn parse(s: &str) -> Option<Format> {
        match s.to_ascii_lowercase().as_str() {
            "e01" | "ewf" => Some(Format::E01),
            "aff4" => Some(Format::Aff4),
            "raw" | "dd" | "img" => Some(Format::Raw),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Format::E01 => "e01",
            Format::Aff4 => "aff4",
            Format::Raw => "raw",
        }
    }
}

/// Compression. E01: `none`, `fast`, `best` (zlib). AFF4: `none`, `snappy`, `lz4`, `deflate`.
/// `fast`/`best` count as `snappy`/`deflate` for AFF4, `snappy`/`lz4` as `fast` for E01.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Compression {
    None,
    Fast,
    Best,
    Snappy,
    Lz4,
    Deflate,
}

impl Compression {
    pub fn parse(s: &str) -> Option<Compression> {
        Some(match s.to_ascii_lowercase().as_str() {
            "none" | "keine" | "off" => Compression::None,
            "fast" | "schnell" => Compression::Fast,
            "best" | "beste" => Compression::Best,
            "snappy" => Compression::Snappy,
            "lz4" => Compression::Lz4,
            "deflate" | "zlib" => Compression::Deflate,
            _ => return None,
        })
    }

    /// The compression `format` actually stores for this choice (see the type's documentation);
    /// raw images are never compressed. The acquisition report records this one.
    pub fn effective(self, format: Format) -> Compression {
        match (format, self) {
            (Format::Raw, _) => Compression::None,
            (Format::E01, Compression::Snappy | Compression::Lz4) => Compression::Fast,
            (Format::E01, Compression::Deflate) => Compression::Best,
            (Format::Aff4, c) => aff4::stream_compression(c),
            (_, c) => c,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Compression::None => "none",
            Compression::Fast => "fast",
            Compression::Best => "best",
            Compression::Snappy => "snappy",
            Compression::Lz4 => "lz4",
            Compression::Deflate => "deflate",
        }
    }
}

/// Repair mode. `Auto` picks the level itself based on what happens while reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Repair {
    /// Read normally; on read errors automatically sector by sector, on severe damage rescue.
    Auto,
    /// No repair attempt: the first read error aborts.
    Off,
    /// Only sector-wise retries, no rescue across damaged zones.
    Sector,
    /// Rescue with a map file from the start (ddrescue method).
    Rescue,
    /// Rescue with more retries, reverse passes and finer skipping.
    Intensive,
}

impl Repair {
    pub fn parse(s: &str) -> Option<Repair> {
        Some(match s.to_ascii_lowercase().as_str() {
            "auto" | "automatisch" => Repair::Auto,
            "off" | "aus" | "none" => Repair::Off,
            "sector" | "sektor" | "sektorweise" => Repair::Sector,
            "rescue" | "rettung" => Repair::Rescue,
            "intensive" | "intensiv" => Repair::Intensive,
            _ => return None,
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Repair::Auto => "auto",
            Repair::Off => "off",
            Repair::Sector => "sector",
            Repair::Rescue => "rescue",
            Repair::Intensive => "intensive",
        }
    }
}

/// Case data that appears in the image (E01 header, AFF4 metadata) and in the report.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Metadata {
    #[serde(default)]
    pub case_number: String,
    #[serde(default)]
    pub evidence_number: String,
    #[serde(default)]
    pub examiner: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub notes: String,
}

/// Errors of an acquisition.
#[derive(Debug, thiserror::Error)]
pub enum AcquireError {
    #[error("{0}")]
    Input(String),
    #[error("Cancelled")]
    Cancelled,
    #[error("Read error at byte {offset}: {source}")]
    Read { offset: u64, source: io::Error },
    #[error("Writing failed ({path}): {source}")]
    Write { path: PathBuf, source: io::Error },
    #[error("Verification failed: {0}")]
    Verify(String),
    #[error("{0}")]
    Io(#[from] io::Error),
}

pub type Result<T> = std::result::Result<T, AcquireError>;

/// Is the program running under WSL? (Windows disks are not visible there.)
pub fn is_wsl() -> bool {
    cfg!(target_os = "linux")
        && std::fs::read_to_string("/proc/sys/kernel/osrelease")
            .is_ok_and(|s| s.to_ascii_lowercase().contains("microsoft"))
}

/// Version of this tool (appears in the image and in the report).
pub const TOOL: &str = concat!("FLOW ", env!("CARGO_PKG_VERSION"));
/// Build of this program: git commit, `+dirty` for a modified tree, or `unknown` (set by the
/// build script shared with the engine, `flown6_engine::ENGINE_BUILD`).
pub const BUILD: &str = env!("FLOWN6_ENGINE_BUILD");
