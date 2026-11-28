//! `flowN6 pr --staging <dir> [--issue]` (rule 5: diff before push, always).
//!
//! Shows everything that reaches the repo (description file in full, fixture only as schema, ground
//! truth, findings, verification package as file list + manifest, PR text), the sentence "These
//! files will become public. The fixture is synthetic, the check passed." and waits for a literal
//! `yes`. There is no `--yes` and no environment-variable bypass. Before the `yes` neither `git`
//! nor `gh` runs. Afterwards: fork branch via the user's GitHub CLI, PR (or issue with `--issue`).

use crate::prompt::Prompter;
use crate::staging::{PUBLISHED_DIRS, Staging, validate_staged, walk};
use crate::{ContribError, Result};
use serde::Serialize;
use std::path::{Path, PathBuf};

pub const PUBLIC_SENTENCE: &str =
    "These files will become public. The fixture is synthetic, the check passed.";
pub const ISSUE_SENTENCE: &str = "These files will become public (issue draft, check not passed).";
pub const DEFAULT_REPO: &str = "FLOW-N6/FLOW";

/// External programs (`git`, `gh`); replaced by a recording in tests.
pub trait CommandRunner {
    fn run(&mut self, program: &str, args: &[String], cwd: Option<&Path>) -> Result<String>;
}

pub struct SystemRunner;

impl CommandRunner for SystemRunner {
    fn run(&mut self, program: &str, args: &[String], cwd: Option<&Path>) -> Result<String> {
        let mut c = std::process::Command::new(program);
        c.args(args).stdin(std::process::Stdio::null());
        crate::contribute::NoConsoleWindow::no_console_window(&mut c);
        if let Some(d) = cwd {
            c.current_dir(d);
        }
        let out = c.output().map_err(|e| {
            ContribError::Input(format!(
                "`{program}` cannot be run ({e}); install the GitHub CLI: https://cli.github.com"
            ))
        })?;
        if !out.status.success() {
            return Err(ContribError::Input(format!(
                "`{program} {}` failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    }
}

#[derive(Debug, Clone)]
pub struct PrOptions {
    pub issue: bool,
    pub repo: String,
    pub base: String,
    pub catalog: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PrResult {
    pub kind: &'static str,
    pub url: String,
    pub branch: String,
    pub commit_message: String,
    pub files: Vec<String>,
}

/// Files under `staging/` that are published (relative, sorted).
pub fn published_files(st: &Staging) -> Vec<String> {
    let mut v = Vec::new();
    for d in PUBLISHED_DIRS {
        for p in walk(&st.root.join(d)) {
            if let Ok(rel) = p.strip_prefix(&st.root) {
                v.push(rel.to_string_lossy().replace('\\', "/"));
            }
        }
    }
    v.sort();
    v
}

/// Simple line diff (LCS) for small text files.
pub fn line_diff(old: &str, new: &str) -> Vec<String> {
    let a: Vec<&str> = old.lines().collect();
    let b: Vec<&str> = new.lines().collect();
    if a.len() * b.len() > 4_000_000 {
        return b.iter().map(|l| format!("+{l}")).collect();
    }
    let mut dp = vec![vec![0u32; b.len() + 1]; a.len() + 1];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            dp[i][j] = if a[i] == b[j] {
                dp[i + 1][j + 1] + 1
            } else {
                dp[i + 1][j].max(dp[i][j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::new();
    while i < a.len() || j < b.len() {
        if i < a.len() && j < b.len() && a[i] == b[j] {
            out.push(format!(" {}", a[i]));
            i += 1;
            j += 1;
        } else if j < b.len() && (i == a.len() || dp[i][j + 1] >= dp[i + 1][j]) {
            out.push(format!("+{}", b[j]));
            j += 1;
        } else {
            out.push(format!("-{}", a[i]));
            i += 1;
        }
    }
    out
}

fn fixture_schema(st: &Staging, rel: &str) -> Vec<String> {
    // fixtures/<package>/<version>/<device-path>
    let parts: Vec<&str> = rel.splitn(4, '/').collect();
    if parts.len() < 4 {
        return vec!["  (no device path)".into()];
    }
    let root = st.root.join(parts[0]).join(parts[1]).join(parts[2]);
    let Ok(img) = flown6_image::open_image(&root) else {
        return vec!["  (not readable)".into()];
    };
    match flown6_engine::inspect::inspect_file(img.as_ref(), parts[3]) {
        Ok(fs) => {
            let mut out = vec![format!(
                "  Type {}, {} bytes (content synthetic, not shown)",
                fs.ty, fs.size
            )];
            if let Some(s) = &fs.sqlite {
                for t in &s.tables {
                    let cols: Vec<String> = t
                        .columns
                        .iter()
                        .map(|c| format!("{} {}", c.name, c.decl_type))
                        .collect();
                    out.push(format!(
                        "  Table {} ({} rows): {}",
                        t.name,
                        t.row_count.unwrap_or(0),
                        cols.join(", ")
                    ));
                }
                for i in &s.indexes {
                    out.push(format!(
                        "  Index {} on {}({})",
                        i.name,
                        i.table,
                        i.columns.join(", ")
                    ));
                }
                for t in &s.triggers {
                    out.push(format!("  Trigger {} on {}", t.name, t.table));
                }
            }
            if let Some(t) = &fs.tree {
                for p in t.paths.iter().take(50) {
                    out.push(format!("  {} : {}", p.path, p.types.join("|")));
                }
            }
            out
        }
        Err(e) => vec![format!("  ({e})")],
    }
}

/// Makes control characters visible (`\u{1b}` instead of ESC). Description file, PR text and names
/// from the fixture come from the model or from the image: with ANSI sequences, `\r` or bidi
/// characters one could otherwise hide or reorder in the terminal what is shown before the `yes`
/// (rule 5).
pub fn visible(line: &str) -> String {
    let hidden = |c: char| {
        (c.is_control() && c != '\t')
            || matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    if !line.chars().any(hidden) {
        return line.to_string();
    }
    let mut out = String::with_capacity(line.len() + 8);
    for c in line.chars() {
        if hidden(c) {
            out.extend(c.escape_unicode());
        } else {
            out.push(c);
        }
    }
    out
}

/// Text shown before the `yes` (complete, except fixture contents).
pub fn render_diff(st: &Staging, opts: &PrOptions, pr_text: &str) -> Vec<String> {
    render_diff_raw(st, opts, pr_text)
        .iter()
        .map(|l| visible(l))
        .collect()
}

fn render_diff_raw(st: &Staging, opts: &PrOptions, pr_text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for rel in published_files(st) {
        let path = st.root.join(&rel);
        out.push(format!("=== catalog/{rel}"));
        if rel.starts_with("fixtures/") {
            out.extend(fixture_schema(st, &rel));
            continue;
        }
        if rel.starts_with("verification/")
            && !rel.ends_with("manifest.json")
            && !rel.ends_with("truth.jsonl")
        {
            let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
            out.push(format!("  {size} bytes (verification package, Git LFS)"));
            continue;
        }
        let new = std::fs::read_to_string(&path).unwrap_or_else(|_| "(binary)".into());
        let old = opts
            .catalog
            .as_ref()
            .and_then(|c| std::fs::read_to_string(c.join(&rel)).ok());
        match old {
            Some(old) if old != new => out.extend(line_diff(&old, &new)),
            Some(_) => {
                out.push("  (same content as in the catalog)".into());
                out.extend(new.lines().map(|l| format!(" {l}")));
            }
            None => out.extend(new.lines().map(|l| format!("+{l}"))),
        }
    }
    out.push(format!(
        "=== {}",
        if opts.issue { "Issue text" } else { "PR text" }
    ));
    out.extend(pr_text.lines().map(|l| format!("  {l}")));
    out
}

/// `catalog(<package>): <artifact> v<n>` from the first staged description file.
pub fn commit_message(st: &Staging) -> Result<(String, String)> {
    let first = st.descriptions().into_iter().next().ok_or_else(|| {
        ContribError::Input("no description files in staging/descriptions".into())
    })?;
    let loaded = flown6_catalog::load_file(&first)
        .map_err(|e| ContribError::Input(format!("{}: {e}", first.display())))?;
    let d = &loaded.desc;
    let msg = format!(
        "catalog({}): {} v{}",
        d.app.package,
        d.artifact_name(),
        d.version
    );
    let branch = format!(
        "catalog/{}-{}-v{}",
        d.app.package,
        d.artifact_name(),
        d.version
    )
    .replace(['_', ' '], "-");
    Ok((msg, branch))
}

fn default_pr_text(st: &Staging) -> String {
    let mut s = String::from("New description file, created with `flowN6 contribute`.\n\n");
    for f in st.descriptions() {
        if let Ok(l) = flown6_catalog::load_file(&f) {
            s.push_str(&format!(
                "- `{}` v{} ({}), source `{}`\n",
                l.desc.id, l.desc.version, l.desc.category, l.desc.source.path_glob
            ));
        }
    }
    s.push_str("\nThe fixture is synthetic (`flowN6 synthesize`); the check runs again in CI.\n");
    s
}

/// Checks before display: validation (for PRs), PII gate over everything published.
fn gate(st: &Staging, issue: bool) -> Result<()> {
    if !issue {
        let reps = validate_staged(st, None);
        if reps.is_empty() {
            return Err(ContribError::Input(
                "no description files in staging/descriptions".into(),
            ));
        }
        let failed: Vec<String> = reps
            .iter()
            .filter(|r| !r.passed)
            .map(|r| r.id.clone().unwrap_or_else(|| r.file.clone()))
            .collect();
        if !failed.is_empty() {
            return Err(ContribError::Validation(format!(
                "Check not passed ({}) – `flowN6 validate` for details or `flowN6 pr --issue` for the issue path",
                failed.join(", ")
            )));
        }
    }
    let mut hits = Vec::new();
    for rel in published_files(st) {
        // Level-2 packages are raw and explicitly confirmed; everything else goes through the PII gate.
        if rel.starts_with("verification/") && is_raw_package(st, &rel) {
            continue;
        }
        hits.extend(flown6_engine::validate::pii_scan_file(
            &st.root.join(&rel),
            &rel,
        ));
    }
    for extra in ["pr.md", "issue.md"] {
        if let Ok(t) = std::fs::read_to_string(st.root.join(extra)) {
            hits.extend(flown6_catalog::pii::scan_text(&t, extra));
        }
    }
    if !hits.is_empty() {
        let lines: Vec<String> = hits
            .iter()
            .take(20)
            .map(|h| format!("{} in {}: {}", h.kind, h.location, h.value))
            .collect();
        return Err(ContribError::Validation(format!(
            "PII gate triggered:\n  {}",
            lines.join("\n  ")
        )));
    }
    Ok(())
}

fn is_raw_package(st: &Staging, rel: &str) -> bool {
    let parts: Vec<&str> = rel.splitn(4, '/').collect();
    if parts.len() < 3 {
        return false;
    }
    std::fs::read_to_string(
        st.root
            .join(parts[0])
            .join(parts[1])
            .join(parts[2])
            .join("manifest.json"),
    )
    .ok()
    .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
    .and_then(|m| m.get("raw").and_then(serde_json::Value::as_bool))
    .unwrap_or(false)
}

fn s(x: &str) -> String {
    x.to_string()
}

fn sha256_of(data: &[u8]) -> Result<String> {
    let only_sha = flown6_image::HashAlgos {
        md5: false,
        sha1: false,
    };
    let mut r = data;
    Ok(flown6_image::hash_reader_with(&mut r, only_sha, Some(data.len() as u64))?.sha256)
}

fn sha256_file(path: &Path) -> Result<String> {
    let only_sha = flown6_image::HashAlgos {
        md5: false,
        sha1: false,
    };
    let mut f = std::fs::File::open(path)?;
    let size = f.metadata().map(|m| m.len()).ok();
    Ok(flown6_image::hash_reader_with(&mut f, only_sha, size)?.sha256)
}

/// State of the published files (relative path, SHA-256) at the time of display.
fn snapshot(st: &Staging) -> Result<Vec<(String, String)>> {
    published_files(st)
        .into_iter()
        .map(|rel| {
            let h = sha256_file(&st.root.join(&rel))?;
            Ok((rel, h))
        })
        .collect()
}

fn changed_since_display(what: &str) -> ContribError {
    ContribError::Abort(format!(
        "not published: {what} changed since it was shown – run `flowN6 pr` again"
    ))
}

/// `owner/name` for `gh`; nothing `gh`/`git` could interpret as an option or URL.
fn check_repo(repo: &str) -> Result<()> {
    let seg = |x: &str| {
        !x.is_empty()
            && !x.starts_with(['-', '.'])
            && x.chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    };
    match repo.split_once('/') {
        Some((owner, name)) if seg(owner) && seg(name) => Ok(()),
        _ => Err(ContribError::Input(format!(
            "--repo `{repo}` does not have the form <owner>/<name>"
        ))),
    }
}

/// Base branch: a simple ref name, no option (`-…`) and no refspec.
fn check_base(base: &str) -> Result<()> {
    let ok = !base.is_empty()
        && !base.starts_with(['-', '/', '.'])
        && !base.contains("..")
        && base
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-/".contains(c));
    if ok {
        Ok(())
    } else {
        Err(ContribError::Input(format!(
            "--base `{base}` is not a valid branch name"
        )))
    }
}

/// The whole flow. `git`/`gh` run only after a literal `yes`.
pub fn pr_flow(
    st: &Staging,
    opts: &PrOptions,
    p: &mut dyn Prompter,
    runner: &mut dyn CommandRunner,
) -> Result<PrResult> {
    if opts.issue && !st.root.join("issue.md").is_file() {
        return Err(ContribError::Input(
            "staging/issue.md missing (the agent writes it after three failed attempts)".into(),
        ));
    }
    check_repo(&opts.repo)?;
    check_base(&opts.base)?;
    // What is shown is what gets published: record the state before check and display and compare
    // after the `yes` (an agent running in parallel can keep writing to staging/ via `flowN6 mcp`).
    let shown = snapshot(st)?;
    gate(st, opts.issue)?;
    let (msg, branch) = commit_message(st)?;
    let text = if opts.issue {
        std::fs::read_to_string(st.root.join("issue.md"))?
    } else {
        std::fs::read_to_string(st.root.join("pr.md")).unwrap_or_else(|_| default_pr_text(st))
    };
    for line in render_diff(st, opts, &text) {
        p.say(&line);
    }
    p.say(if opts.issue {
        ISSUE_SENTENCE
    } else {
        PUBLIC_SENTENCE
    });
    let answer = p.line("Type `yes` literally to publish: ")?;
    if answer != "yes" {
        return Err(ContribError::Abort(
            "not published (no `yes` confirmation)".into(),
        ));
    }
    if snapshot(st)? != shown {
        return Err(changed_since_display("staging/"));
    }
    // --- only from here on git/gh ---
    let files: Vec<String> = shown.iter().map(|(rel, _)| rel.clone()).collect();
    let branch = if opts.issue {
        branch.replacen("catalog/", "issue/", 1)
    } else {
        branch
    };
    runner.run("gh", &[s("auth"), s("status")], None)?;
    let user = runner.run("gh", &[s("api"), s("user"), s("--jq"), s(".login")], None)?;
    if user.is_empty() || !user.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
        return Err(ContribError::Input(format!(
            "GitHub login `{user}` not usable"
        )));
    }
    let name = opts.repo.rsplit('/').next().unwrap_or("flown6").to_string();
    runner.run(
        "gh",
        &[s("repo"), s("fork"), opts.repo.clone(), s("--clone=false")],
        None,
    )?;
    let tmp = st.tempdir()?;
    let clone = tmp.path().join("repo");
    runner.run(
        "gh",
        &[
            s("repo"),
            s("clone"),
            format!("{user}/{name}"),
            clone.display().to_string(),
            s("--"),
            s("--depth"),
            s("1"),
        ],
        None,
    )?;
    std::fs::create_dir_all(&clone)?;
    let git =
        |runner: &mut dyn CommandRunner, args: &[String]| runner.run("git", args, Some(&clone));
    git(
        runner,
        &[
            s("remote"),
            s("add"),
            s("upstream"),
            format!("https://github.com/{}.git", opts.repo),
        ],
    )?;
    git(
        runner,
        &[
            s("fetch"),
            s("--depth"),
            s("1"),
            s("upstream"),
            opts.base.clone(),
        ],
    )?;
    git(
        runner,
        &[s("checkout"), s("-b"), branch.clone(), s("FETCH_HEAD")],
    )?;
    for (rel, hash) in &shown {
        let dst = clone.join("catalog").join(rel);
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // Copy exactly the content shown (fork/clone/fetch take time; staging/ may have changed
        // in the meantime).
        let data = std::fs::read(st.root.join(rel))?;
        if &sha256_of(&data)? != hash {
            return Err(changed_since_display(rel));
        }
        std::fs::write(&dst, data)?;
    }
    git(runner, &[s("add"), s("catalog")])?;
    let commit_msg = if opts.issue {
        format!("{msg} (draft for issue)")
    } else {
        msg.clone()
    };
    git(runner, &[s("commit"), s("-m"), commit_msg])?;
    git(runner, &[s("push"), s("-u"), s("origin"), branch.clone()])?;
    let body = tmp.path().join("body.md");
    let url = if opts.issue {
        std::fs::write(
            &body,
            format!(
                "{text}\n\nFiles (description file draft, fixture, verification package): https://github.com/{user}/{name}/tree/{branch}\n"
            ),
        )?;
        runner.run(
            "gh",
            &[
                s("issue"),
                s("create"),
                s("--repo"),
                opts.repo.clone(),
                s("--title"),
                msg.clone(),
                s("--body-file"),
                body.display().to_string(),
            ],
            None,
        )?
    } else {
        std::fs::write(&body, &text)?;
        runner.run(
            "gh",
            &[
                s("pr"),
                s("create"),
                s("--repo"),
                opts.repo.clone(),
                s("--base"),
                opts.base.clone(),
                s("--head"),
                format!("{user}:{branch}"),
                s("--title"),
                msg.clone(),
                s("--body-file"),
                body.display().to_string(),
            ],
            None,
        )?
    };
    Ok(PrResult {
        kind: if opts.issue { "issue" } else { "pr" },
        url,
        branch,
        commit_message: msg,
        files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_lines() {
        assert_eq!(
            line_diff("a\nb\nc", "a\nx\nc"),
            vec![" a", "+x", "-b", " c"]
        );
        assert_eq!(line_diff("", "a"), vec!["+a"]);
    }

    #[test]
    fn control_characters_become_visible() {
        assert_eq!(visible("+id: a/b\tc ä"), "+id: a/b\tc ä");
        assert_eq!(
            visible("+x\u{1b}[1A\u{1b}[2K\rharmlos"),
            "+x\\u{1b}[1A\\u{1b}[2K\\u{d}harmlos"
        );
        assert_eq!(visible("a\u{202e}b\u{7f}"), "a\\u{202e}b\\u{7f}");
    }

    #[test]
    fn repo_and_base_cannot_be_options() {
        assert!(check_repo("FLOW-N6/FLOW").is_ok());
        assert!(check_repo("my-org/my.repo_1").is_ok());
        for bad in [
            "",
            "flowN6",
            "--help",
            "-x/y",
            "a/-y",
            "a/b/c",
            "a b/c",
            "https://evil.example/a/b",
            "a/..",
        ] {
            assert!(check_repo(bad).is_err(), "{bad}");
        }
        assert!(check_base("main").is_ok());
        assert!(check_base("release/1.2").is_ok());
        for bad in [
            "",
            "--upload-pack=x",
            "-f",
            "a..b",
            "+refs/heads/*:refs/x",
            "a b",
            "/x",
        ] {
            assert!(check_base(bad).is_err(), "{bad}");
        }
    }
}
