//! shell_history extractor (ADR 0058): command history of bash, zsh and fish, one row per command.
//!
//! - bash (`.bash_history`): one line per command; with `HISTTIMEFORMAT` preceded by `#<unix-seconds>`.
//! - zsh (`.zsh_history`, `.histfile`): "extended history" `: <unix-seconds>:<duration>;<command>`, otherwise
//!   one line per command; multi-line commands end with `\` and continue.
//! - fish (`fish_history`): `- cmd: <command>` followed by the line `  when: <unix-seconds>`.
//!
//! Columns: `command`, `time` (Unix seconds or empty), `duration` (zsh), `shell`, `line`
//! (line number in the file, 1-based).

use super::{Emit, ExtractCtx, ExtractError, Extractor, MAX_IN_MEMORY, Row, read_all};
use crate::value::Value;
use flown6_catalog::Source;
use flown6_image::ReadSeek;
use indexmap::IndexMap;

pub struct ShellHistoryExtractor;

#[derive(Debug, PartialEq)]
pub(crate) struct Cmd {
    pub command: String,
    pub time: Option<i64>,
    pub duration: Option<i64>,
    pub shell: &'static str,
    pub line: usize,
}

/// zsh history (recognised by the file name, as in [`parse`]).
fn is_zsh(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    !lower.contains("fish") && (lower.contains("zsh") || lower.contains("histfile"))
}

/// zsh stores some bytes from 0x83 upwards "metafied" (0x83, then byte ^ 0x20); convert back.
/// Only for zsh: in the UTF-8 of other shells 0x83 is an ordinary continuation byte (Cyrillic "у" =
/// D1 83, Katakana = E3 83 xx); converting back would destroy such text.
fn unmetafy(data: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(data.len());
    let mut it = data.iter();
    while let Some(&b) = it.next() {
        if b == 0x83 {
            if let Some(&n) = it.next() {
                bytes.push(n ^ 0x20);
            }
        } else {
            bytes.push(b);
        }
    }
    bytes
}

/// fish escapes `\` as `\\` and a line break as `\n`; resolved in one pass, so that an
/// escaped backslash before `n` stays a backslash and an `n`.
fn fish_unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('n') => out.push('\n'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

pub(crate) fn parse(name: &str, text: &str) -> Vec<Cmd> {
    let lower = name.to_ascii_lowercase();
    let lines: Vec<&str> = text
        .lines()
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();
    let mut out = Vec::new();
    if lower.contains("fish") {
        let mut i = 0;
        while i < lines.len() {
            if let Some(c) = lines[i].strip_prefix("- cmd: ") {
                let mut cmd = Cmd {
                    command: fish_unescape(c),
                    time: None,
                    duration: None,
                    shell: "fish",
                    line: i + 1,
                };
                if let Some(t) = lines
                    .get(i + 1)
                    .and_then(|l| l.trim().strip_prefix("when: "))
                {
                    cmd.time = t.trim().parse().ok();
                }
                out.push(cmd);
            }
            i += 1;
        }
        return out;
    }
    let zsh = is_zsh(name);
    let mut pending_time: Option<i64> = None;
    let mut i = 0;
    while i < lines.len() {
        let l = lines[i];
        let start = i;
        if !zsh
            && let Some(t) = l.strip_prefix('#')
            && let Ok(v) = t.trim().parse::<i64>()
        {
            pending_time = Some(v);
            i += 1;
            continue;
        }
        let (mut cmd, time, duration) = match l.strip_prefix(": ").and_then(|r| r.split_once(';')) {
            Some((meta, c)) if zsh || meta.contains(':') => {
                let (t, d) = meta.split_once(':').unwrap_or((meta, ""));
                (c.to_string(), t.trim().parse().ok(), d.trim().parse().ok())
            }
            _ => (l.to_string(), pending_time.take(), None),
        };
        // zsh: continuation lines (command ends with `\`).
        while zsh && cmd.ends_with('\\') && i + 1 < lines.len() {
            cmd.pop();
            cmd.push('\n');
            i += 1;
            cmd.push_str(lines[i]);
        }
        if !cmd.trim().is_empty() {
            out.push(Cmd {
                command: cmd,
                time,
                duration,
                shell: if zsh { "zsh" } else { "bash" },
                line: start + 1,
            });
        }
        i += 1;
    }
    out
}

impl Extractor for ShellHistoryExtractor {
    fn rows(
        &self,
        file: &mut dyn ReadSeek,
        _spec: &Source,
        ctx: &ExtractCtx<'_>,
        emit: &mut Emit<'_>,
    ) -> Result<(), ExtractError> {
        let data = read_all(file, "shell_history", ctx.entry.size.min(MAX_IN_MEMORY))?;
        let name = ctx.entry.path.rsplit('/').next().unwrap_or(&ctx.entry.path);
        let bytes = if is_zsh(name) { unmetafy(&data) } else { data };
        let text = String::from_utf8_lossy(&bytes);
        for (i, c) in parse(name, &text).into_iter().enumerate() {
            let mut m = IndexMap::new();
            m.insert("command".into(), Value::Text(c.command));
            m.insert("time".into(), c.time.map_or(Value::Null, Value::Int));
            m.insert(
                "duration".into(),
                c.duration.map_or(Value::Null, Value::Int),
            );
            m.insert("shell".into(), Value::Text(c.shell.into()));
            m.insert("line".into(), Value::Int(c.line as i64));
            emit(Row {
                source_ref: format!("line:{}", c.line),
                node: Value::Map(m),
                key: None,
                index: Some(i),
            })?;
        }
        // More than the memory limit: only the beginning was read – report instead of silently truncating.
        if ctx.entry.size > MAX_IN_MEMORY {
            return Err(ExtractError::TooLarge {
                kind: "shell_history",
                size: ctx.entry.size,
                limit: MAX_IN_MEMORY,
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fish_escapes_in_one_pass() {
        assert_eq!(fish_unescape(r"printf 'x\\ny'"), "printf 'x\\ny'");
        assert_eq!(fish_unescape(r"two\nlines"), "two\nlines");
    }

    #[test]
    fn bash_with_and_without_times() {
        let c = parse(
            ".bash_history",
            "ls -la\n#1617362711\nsudo dd if=/dev/sdb of=x\n\ncd /tmp\n",
        );
        assert_eq!(c.len(), 3);
        assert_eq!(c[0].time, None);
        assert_eq!(c[1].command, "sudo dd if=/dev/sdb of=x");
        assert_eq!(c[1].time, Some(1_617_362_711));
        assert_eq!(c[1].line, 3);
        assert_eq!(c[2].time, None);
    }

    #[test]
    fn zsh_extended_and_multiline() {
        let c = parse(
            ".zsh_history",
            ": 1700000000:3;echo a\\\nb\n: 1700000100:0;ls\nplain\n",
        );
        assert_eq!(c[0].command, "echo a\nb");
        assert_eq!((c[0].time, c[0].duration), (Some(1_700_000_000), Some(3)));
        assert_eq!(c[1].command, "ls");
        assert_eq!(c[2].command, "plain");
        assert_eq!(c[2].time, None);
    }

    /// Only zsh is converted back: UTF-8 with the continuation byte 0x83 stays intact in bash and fish.
    #[test]
    fn metafied_bytes_only_in_zsh() {
        let text = "echo улица ムービー";
        assert!(text.as_bytes().contains(&0x83));
        assert!(!is_zsh(".bash_history") && !is_zsh("fish_history"));
        assert!(is_zsh(".zsh_history") && is_zsh(".histfile"));
        // zsh writes 0x83 as 0x83 0xA3 and e.g. 0x91 as 0x83 0xB1.
        let mut meta = Vec::new();
        for &b in text.as_bytes() {
            if (0x83..=0xA0).contains(&b) {
                meta.extend([0x83, b ^ 0x20]);
            } else {
                meta.push(b);
            }
        }
        assert_ne!(meta, text.as_bytes());
        assert_eq!(unmetafy(&meta), text.as_bytes());
        // Converting back would destroy the same bytes without metafy (bash).
        assert_ne!(unmetafy(text.as_bytes()), text.as_bytes());
    }

    #[test]
    fn fish() {
        let c = parse(
            "fish_history",
            "- cmd: git status\n  when: 1700000200\n- cmd: echo hi\\nthere\n",
        );
        assert_eq!(c[0].time, Some(1_700_000_200));
        assert_eq!(c[1].command, "echo hi\nthere");
        assert_eq!(c[1].shell, "fish");
    }
}
