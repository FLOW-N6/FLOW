//! Catalog of the models FLOW can download and run locally (ADR 0071). Only metadata lives in the
//! repository; the model files are downloaded on request (or imported as a package) into the
//! models folder. Every model is pinned to one commit of its repository on the model host, and
//! every file to its exact size and digest (SHA-256 of the content for large files kept in LFS,
//! the git blob id for small files kept in git); a download that does not match is discarded.
//! The SHA-256 of every file is recorded in the model's manifest (`flow-model.json`), and the
//! SHA-256 of the whole model ends up in every result.
//!
//! Updating a pin: `GET <source>/api/models/<repo>/revision/main` → `sha` (the commit), then
//! `GET <source>/api/models/<repo>/tree/<sha>` → per file `size`, `oid` (git blob id) and
//! `lfs.oid` (SHA-256 of the content for LFS files).

use serde::Serialize;

/// Task of a model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Task {
    Transcribe,
    Translate,
}

/// Local engine that runs the model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    /// Whisper with candle (safetensors, `config.json`, `tokenizer.json`): models installed before
    /// ADR 0084 and own imports.
    Whisper,
    /// Whisper with whisper.cpp in the helper `flown6-whisper` (one GGML `.bin` file, ADR 0084):
    /// graphics card via Vulkan/Metal where there is one.
    WhisperCpp,
    /// T5 family, quantized GGUF (MADLAD-400).
    T5,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogModel {
    pub id: &'static str,
    pub task: Task,
    pub engine: Engine,
    pub title: &'static str,
    /// Repository on the model host (`<source>/<repo>/resolve/<revision>/<file>`).
    pub repo: &'static str,
    /// Full commit id (40 hex digits) the download is pinned to; never a branch name.
    pub revision: &'static str,
    pub files: &'static [CatalogFile],
    /// Approximate download size in MB.
    pub size_mb: u32,
    /// Working memory needed (approximate, MB).
    pub ram_mb: u32,
    pub license: &'static str,
    /// Short note for the choice (speed, quality).
    pub note: &'static str,
    /// Suggested for machines with (`gpu`) or without (`cpu`) graphics card, or both.
    pub recommended: &'static str,
}

/// Expected digest of a file of a pinned revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum FileDigest {
    /// SHA-256 of the content (files kept in LFS/Xet: `lfs.oid` on the model host).
    Sha256(&'static str),
    /// Git blob id: SHA-1 over `blob <size>\0` + content (small files kept in git: `oid`).
    GitBlob(&'static str),
}

/// A file of a catalog model with its exact size and digest at the pinned revision.
#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogFile {
    pub name: &'static str,
    pub size: u64,
    pub digest: FileDigest,
}

const fn lfs(name: &'static str, size: u64, sha256: &'static str) -> CatalogFile {
    CatalogFile {
        name,
        size,
        digest: FileDigest::Sha256(sha256),
    }
}

const fn git(name: &'static str, size: u64, blob: &'static str) -> CatalogFile {
    CatalogFile {
        name,
        size,
        digest: FileDigest::GitBlob(blob),
    }
}

/// Model files of whisper.cpp (MIT, converted from OpenAI's checkpoints by the whisper.cpp project).
const GGML_REPO: &str = "ggerganov/whisper.cpp";

/// Commit of `ggerganov/whisper.cpp` on the model host the `ggml-*.bin` files are pinned to (sizes
/// and `lfs.oid` from its file list, 2026-11-26; large-v3 turbo also checked against a download).
const GGML_REVISION: &str = "5359861c739e955e79d9a303bcbc70fb988958b1";

/// Whether a model is pinned (commit id as revision).
pub fn pinned(m: &CatalogModel) -> bool {
    m.revision.len() == 40 && m.revision.bytes().all(|b| b.is_ascii_hexdigit())
}

pub const MODELS: &[CatalogModel] = &[
    CatalogModel {
        id: "whisper-large-v3-turbo",
        task: Task::Transcribe,
        engine: Engine::WhisperCpp,
        title: "Whisper large-v3 turbo",
        repo: GGML_REPO,
        revision: GGML_REVISION,
        files: &[lfs(
            "ggml-large-v3-turbo.bin",
            1624555275,
            "1fc70f774d38eb169993ac391eea357ef47c88757ef72ee5943879b7e8e2bc69",
        )],
        size_mb: 1549,
        ram_mb: 4000,
        license: "MIT",
        note: "Good quality, about 8× faster than large-v3. Long English recordings: parts may be left out.",
        recommended: "both",
    },
    CatalogModel {
        id: "whisper-large-v3",
        task: Task::Transcribe,
        engine: Engine::WhisperCpp,
        title: "Whisper large-v3",
        repo: GGML_REPO,
        revision: GGML_REVISION,
        files: &[lfs(
            "ggml-large-v3.bin",
            3095033483,
            "64d182b440b98d5203c4f9bd541544d84c605196c4f7b845dfa11fb23594d1e2",
        )],
        size_mb: 2952,
        ram_mb: 7000,
        license: "MIT",
        note: "Best quality; slow without a graphics card.",
        recommended: "gpu",
    },
    CatalogModel {
        id: "whisper-medium",
        task: Task::Transcribe,
        engine: Engine::WhisperCpp,
        title: "Whisper medium",
        repo: GGML_REPO,
        revision: GGML_REVISION,
        files: &[lfs(
            "ggml-medium.bin",
            1533763059,
            "6c14d5adee5f86394037b4e4e8b59f1673b6cee10e3cf0b11bbdbee79c156208",
        )],
        size_mb: 1463,
        ram_mb: 6000,
        license: "MIT",
        note: "Older generation; large-v3 turbo is usually better and faster.",
        recommended: "gpu",
    },
    CatalogModel {
        id: "whisper-small",
        task: Task::Transcribe,
        engine: Engine::WhisperCpp,
        title: "Whisper small",
        repo: GGML_REPO,
        revision: GGML_REVISION,
        files: &[lfs(
            "ggml-small.bin",
            487601967,
            "1be3a9b2063867b937e64e2ec7483364a79917e157fa98c5d94b5c1fffea987b",
        )],
        size_mb: 465,
        ram_mb: 2000,
        license: "MIT",
        note: "Fast on the CPU, clearly weaker on dialects, noise and rare languages.",
        recommended: "cpu",
    },
    CatalogModel {
        id: "whisper-base",
        task: Task::Transcribe,
        engine: Engine::WhisperCpp,
        title: "Whisper base",
        repo: GGML_REPO,
        revision: GGML_REVISION,
        files: &[lfs(
            "ggml-base.bin",
            147951465,
            "60ed5bc3dd14eea856493d334349b405782ddcaf0028d4b5df4088345fba2efe",
        )],
        size_mb: 141,
        ram_mb: 800,
        license: "MIT",
        note: "Only for a first look; many errors.",
        recommended: "cpu",
    },
    CatalogModel {
        id: "whisper-tiny",
        task: Task::Transcribe,
        engine: Engine::WhisperCpp,
        title: "Whisper tiny",
        repo: GGML_REPO,
        revision: GGML_REVISION,
        files: &[lfs(
            "ggml-tiny.bin",
            77691713,
            "be07e048e1e599ad46341c8d2a135645097a538221678b7acdd1b1919c6e1b21",
        )],
        size_mb: 74,
        ram_mb: 500,
        license: "MIT",
        note: "For trying out the setup; not for evaluation.",
        recommended: "cpu",
    },
    CatalogModel {
        id: "madlad400-3b-mt-q4k",
        task: Task::Translate,
        engine: Engine::T5,
        title: "MADLAD-400 3B (quantized)",
        repo: "jbochi/madlad400-3b-mt",
        revision: "bb45f1851bf13a0b8f4fcd9ecadf2cdb7cf22439",
        files: &[
            git(
                "config.json",
                749,
                "11c12599ab543aec9dca774479345e610b24a60a",
            ),
            lfs(
                "tokenizer.json",
                16629031,
                "a2799ccc696b752ba00c34f58726bfe253a04921ceb6cfc620400f560474790b",
            ),
            lfs(
                "model-q4k.gguf",
                1654597280,
                "ea6e5531a3e95213c7f0635988d119e078a655c09306e47851e15d4c0c3f9c37",
            ),
        ],
        size_mb: 1600,
        ram_mb: 3000,
        license: "Apache-2.0",
        note: "One model for over 400 languages, free licence; runs on the CPU.",
        recommended: "both",
    },
];

pub fn get(id: &str) -> Option<&'static CatalogModel> {
    MODELS.iter().find(|m| m.id == id)
}

/// Whisper language codes in token order (`<|en|>` … `<|yue|>`).
pub const WHISPER_LANGUAGES: &[&str] = &[
    "en", "zh", "de", "es", "ru", "ko", "fr", "ja", "pt", "tr", "pl", "ca", "nl", "ar", "sv", "it",
    "id", "hi", "fi", "vi", "he", "uk", "el", "ms", "cs", "ro", "da", "hu", "ta", "no", "th", "ur",
    "hr", "bg", "lt", "la", "mi", "ml", "cy", "sk", "te", "fa", "lv", "bn", "sr", "az", "sl", "kn",
    "et", "mk", "br", "eu", "is", "hy", "ne", "mn", "bs", "kk", "sq", "sw", "gl", "mr", "pa", "si",
    "km", "sn", "yo", "so", "af", "oc", "ka", "be", "tg", "sd", "gu", "am", "yi", "lo", "uz", "fo",
    "ht", "ps", "tk", "nn", "mt", "sa", "lb", "my", "bo", "tl", "mg", "as", "tt", "haw", "ln",
    "ha", "ba", "jw", "su", "yue",
];

#[cfg(test)]
mod tests {
    #[test]
    fn ids_unique_and_files_present() {
        let mut ids: Vec<_> = super::MODELS.iter().map(|m| m.id).collect();
        ids.sort();
        let n = ids.len();
        ids.dedup();
        assert_eq!(n, ids.len());
        let hex = |s: &str, n: usize| {
            s.len() == n
                && s.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        };
        for m in super::MODELS {
            if m.engine == super::Engine::WhisperCpp {
                assert!(
                    m.files.len() == 1 && m.files[0].name.ends_with(".bin"),
                    "{}",
                    m.id
                );
            } else {
                let names: Vec<_> = m.files.iter().map(|f| f.name).collect();
                assert!(names.contains(&"config.json"), "{}", m.id);
                assert!(names.contains(&"tokenizer.json"), "{}", m.id);
            }
            // Pinned to a commit, never a branch; every file with size and a full digest.
            assert!(
                hex(m.revision, 40),
                "{}: revision must be a commit id",
                m.id
            );
            for f in m.files {
                assert!(f.size > 0, "{} {}", m.id, f.name);
                match f.digest {
                    super::FileDigest::Sha256(d) => assert!(hex(d, 64), "{} {}", m.id, f.name),
                    super::FileDigest::GitBlob(d) => assert!(hex(d, 40), "{} {}", m.id, f.name),
                }
            }
            // The advertised size matches the pinned files (within rounding).
            let mb = m.files.iter().map(|f| f.size).sum::<u64>() / 1_000_000;
            assert!(
                mb.abs_diff(u64::from(m.size_mb)) <= mb / 10 + 5,
                "{}: {mb} MB",
                m.id
            );
        }
        assert_eq!(super::WHISPER_LANGUAGES.len(), 100);
    }
}
