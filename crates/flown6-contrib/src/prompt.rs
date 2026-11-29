//! Interactive confirmations (only `contribute`, `pr`, `share`, `truth extract`).
//!
//! Display goes to stderr so stdout belongs to the result (or `--json`). EOF on stdin is
//! an abort by the user (exit 3) – without a TTY and without input nothing proceeds.

use crate::{ContribError, Result};
use std::io::{BufRead, Write};

pub trait Prompter {
    /// Shows `prompt` and reads one line (without line ending). EOF → [`ContribError::Abort`].
    fn line(&mut self, prompt: &str) -> Result<String>;
    /// Prints one line for the user.
    fn say(&mut self, text: &str);
    /// A question whose answer is one or (`multi`) several of `options`, given as their numbers
    /// (`2` or `1,3`) – or free text. A terminal just asks; a UI can show the options to tick.
    fn choose(&mut self, prompt: &str, _options: &[Choice], _multi: bool) -> Result<String> {
        self.line(prompt)
    }
}

/// An option of [`Prompter::choose`]; its number is its position, starting at 1.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Choice {
    pub label: String,
    pub detail: String,
}

/// The options named in an answer to [`Prompter::choose`] (`2`, `1,3`, `1 3`), in the order given
/// and without repeats. `None` if the answer is not made of valid numbers only: then it is free text.
pub fn chosen(answer: &str, options: usize) -> Option<Vec<usize>> {
    let mut out = Vec::new();
    for part in answer.split([',', ' ', ';']).filter(|s| !s.is_empty()) {
        let n = part.parse::<usize>().ok()?;
        if !(1..=options).contains(&n) {
            return None;
        }
        if !out.contains(&(n - 1)) {
            out.push(n - 1);
        }
    }
    (!out.is_empty()).then_some(out)
}

/// stdin/stderr.
pub struct StdPrompter;

impl Prompter for StdPrompter {
    fn line(&mut self, prompt: &str) -> Result<String> {
        let mut err = std::io::stderr();
        let _ = write!(err, "{prompt}");
        let _ = err.flush();
        let mut s = String::new();
        let n = std::io::stdin().lock().read_line(&mut s)?;
        if n == 0 {
            let _ = writeln!(err);
            return Err(ContribError::Abort("aborted (no input)".into()));
        }
        Ok(s.trim_end_matches(['\n', '\r']).to_string())
    }

    fn say(&mut self, text: &str) {
        // The guided mode talks to the user at the terminal.
        flown6_log::say(text);
    }
}

/// For a UI (start page "Analysis"): every output as a JSON line on stdout
/// (`{"t":"say","text":…}`, `{"t":"ask","text":…}`), every answer as one line on stdin.
/// The UI passes the user's input through verbatim, including the `yes` before publishing.
pub struct JsonPrompter;

impl JsonPrompter {
    pub fn emit(event: &serde_json::Value) {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{event}");
        let _ = out.flush();
    }
}

impl Prompter for JsonPrompter {
    fn line(&mut self, prompt: &str) -> Result<String> {
        JsonPrompter::emit(&serde_json::json!({ "t": "ask", "text": prompt }));
        let mut s = String::new();
        if std::io::stdin().lock().read_line(&mut s)? == 0 {
            return Err(ContribError::Abort("aborted (no input)".into()));
        }
        Ok(s.trim_end_matches(['\n', '\r']).to_string())
    }

    fn say(&mut self, text: &str) {
        JsonPrompter::emit(&serde_json::json!({ "t": "say", "text": text }));
    }

    fn choose(&mut self, prompt: &str, options: &[Choice], multi: bool) -> Result<String> {
        JsonPrompter::emit(
            &serde_json::json!({ "t": "ask", "text": prompt, "options": options, "multi": multi }),
        );
        let mut s = String::new();
        if std::io::stdin().lock().read_line(&mut s)? == 0 {
            return Err(ContribError::Abort("aborted (no input)".into()));
        }
        Ok(s.trim_end_matches(['\n', '\r']).to_string())
    }
}

/// For tests: fixed answers, then EOF; everything shown is collected.
#[derive(Default)]
pub struct ScriptedPrompter {
    pub answers: std::collections::VecDeque<String>,
    pub shown: Vec<String>,
}

impl ScriptedPrompter {
    pub fn new(answers: &[&str]) -> ScriptedPrompter {
        ScriptedPrompter {
            answers: answers.iter().map(|s| s.to_string()).collect(),
            shown: Vec::new(),
        }
    }
}

impl Prompter for ScriptedPrompter {
    fn line(&mut self, prompt: &str) -> Result<String> {
        self.shown.push(prompt.to_string());
        self.answers
            .pop_front()
            .ok_or_else(|| ContribError::Abort("aborted (no input)".into()))
    }

    fn say(&mut self, text: &str) {
        self.shown.push(text.to_string());
    }
}

/// Yes/no with default no: only `yes`, `y`, `ja`, `j` count as consent.
pub fn confirm(p: &mut dyn Prompter, question: &str) -> Result<bool> {
    let a = p.line(&format!("{question} [y/N] "))?;
    Ok(matches!(
        a.trim().to_lowercase().as_str(),
        "ja" | "j" | "yes" | "y"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chosen_reads_numbers_or_leaves_free_text() {
        assert_eq!(chosen("2", 3), Some(vec![1]));
        assert_eq!(chosen("1,3", 3), Some(vec![0, 2]));
        assert_eq!(chosen(" 3 1, 3 ", 3), Some(vec![2, 0]));
        // Out of range or not a number: a package name typed by hand.
        assert_eq!(chosen("4", 3), None);
        assert_eq!(chosen("0", 3), None);
        assert_eq!(chosen("com.example.app", 3), None);
        assert_eq!(chosen("1,com.example", 3), None);
        assert_eq!(chosen("", 3), None);
        assert_eq!(chosen("1", 0), None);
    }
}

/// Colors only green (passed), yellow (draft), red (failed) – and only on a terminal.
#[derive(Clone, Copy)]
pub enum Color {
    Green,
    Yellow,
    Red,
}

pub fn colored(text: &str, c: Color) -> String {
    use std::io::IsTerminal;
    if !std::io::stderr().is_terminal() || std::env::var_os("NO_COLOR").is_some() {
        return text.to_string();
    }
    let code = match c {
        Color::Green => 32,
        Color::Yellow => 33,
        Color::Red => 31,
    };
    format!("\x1b[{code}m{text}\x1b[0m")
}
