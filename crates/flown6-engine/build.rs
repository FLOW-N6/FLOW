//! Build identity (`FLOWN6_ENGINE_BUILD`): the git commit the program was built from, with
//! `+dirty` if tracked files differed from it, so that case files, run reports and acquisition
//! reports made by different builds of the same version can be told apart.
//!
//! Order: the environment variable `FLOWN6_BUILD_COMMIT` (release builds from a source archive or
//! a container without `.git`), otherwise `git` in the source tree, otherwise `unknown`.
//!
//! The script runs again when `HEAD`, the current branch or the git index change (a commit, a
//! checkout, `git add`). Editing a tracked file without staging it does not trigger a new run on
//! its own: that would recompile the engine and everything above it on every edit anywhere in the
//! tree. Release builds come from a clean checkout, so `+dirty` is exact there.
//!
//! Shared with `flown6-acquire` (`build = "../flown6-engine/build.rs"`), which records the same
//! identity in acquisition reports.
use std::path::{Path, PathBuf};
use std::process::Command;

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn main() {
    println!("cargo:rerun-if-env-changed=FLOWN6_BUILD_COMMIT");
    let build = match std::env::var("FLOWN6_BUILD_COMMIT") {
        Ok(v) if !v.trim().is_empty() => v.trim().to_string(),
        _ => from_git().unwrap_or_else(|| "unknown".into()),
    };
    println!("cargo:rustc-env=FLOWN6_ENGINE_BUILD={build}");
}

fn from_git() -> Option<String> {
    let dir = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR")?);
    let commit = git(&dir, &["rev-parse", "--short=12", "HEAD"])?;
    if commit.is_empty() {
        return None;
    }
    // A worktree has its own HEAD and index; branches live in the common folder.
    let abs = |p: String| {
        let p = PathBuf::from(p);
        if p.is_absolute() { p } else { dir.join(p) }
    };
    if let Some(git_dir) = git(&dir, &["rev-parse", "--git-dir"]).map(abs) {
        for f in ["HEAD", "index"] {
            println!("cargo:rerun-if-changed={}", git_dir.join(f).display());
        }
    }
    if let Some(common) = git(&dir, &["rev-parse", "--git-common-dir"]).map(abs) {
        println!(
            "cargo:rerun-if-changed={}",
            common.join("packed-refs").display()
        );
        if let Some(head) = git(&dir, &["symbolic-ref", "-q", "HEAD"]) {
            println!("cargo:rerun-if-changed={}", common.join(head).display());
        }
    }
    let dirty = git(&dir, &["status", "--porcelain", "--untracked-files=no"])
        .is_some_and(|s| !s.is_empty());
    Some(if dirty {
        format!("{commit}+dirty")
    } else {
        commit
    })
}
