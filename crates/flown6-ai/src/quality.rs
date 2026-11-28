//! Plausibility checks on transcripts (ADR 0071), the same for every service: a weak or foreign
//! service gets the same checks as the local engine.
//!
//! Known failures of Whisper-type models:
//!
//! - text made up on silence, noise or music: credits and subtitle notes from the training data
//!   ("Untertitel im Auftrag des ZDF", "Thanks for watching"), a lone "you", only punctuation,
//! - endless repetition of a phrase,
//! - far too much text for the duration.
//!
//! Credits, a lone "you" and pure punctuation are always removed. Short phrases of thanks are only
//! removed when a segment consists of nothing else and either the engine itself doubts that there
//! is speech (`noSpeech` ≥ 0.4) or the segment lasts longer than such a phrase can (> 4 s) —
//! "Danke." can also be a real voice message. Removed text is kept as a flag, never silently.

use flown6_case::enrich::Segment;

/// Credits and subtitle notes: never spoken in a voice message.
const CREDITS: &[&str] = &[
    "untertitel im auftrag des zdf",
    "untertitel der amara.org-community",
    "untertitelung des zdf",
    "untertitel von stephanie geiges",
    "sous-titres réalisés par",
    "sous-titrage st'",
    "sous-titrage société radio-canada",
    "subtitles by the amara.org community",
    "subtitles by",
    "transcription by castingwords",
    "thanks for watching",
    "thank you for watching",
    "danke fürs zuschauen",
    "please subscribe",
    "abonniert den kanal",
    "продолжение следует",
    "субтитры сделал",
    "субтитры подогнал",
    "редактор субтитров",
    "sottotitoli creati dalla comunità amara.org",
    "subtítulos realizados por la comunidad de amara.org",
    "ondertiteling door",
    "napisy stworzone przez społeczność amara.org",
    "altyazı m.k.",
    "字幕由amara.org社区提供",
    "請不吝點贊",
    "ご視聴ありがとうございました",
    "www.mooji.org",
];

/// Phrases of thanks that models add to silence; real only with other content.
const THANKS: &[&str] = &[
    "thank you",
    "thank you.",
    "thanks.",
    "vielen dank.",
    "vielen dank",
    "danke.",
    "danke schön.",
    "merci.",
    "gracias.",
    "grazie.",
    "спасибо.",
    "bye.",
    "tschüss.",
];

fn norm(s: &str) -> String {
    s.trim().to_lowercase()
}

fn only_punct(s: &str) -> bool {
    !s.chars().any(char::is_alphanumeric)
}

/// Repeated phrase (a run of the same 1–8 words at least 4 times): shortened to one occurrence.
fn collapse_repetition(text: &str) -> Option<String> {
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.len() < 8 {
        return None;
    }
    for n in 1..=8usize {
        let mut i = 0;
        while i + n * 4 <= words.len() {
            let unit = &words[i..i + n];
            let mut k = 1;
            while i + (k + 1) * n <= words.len() && &words[i + k * n..i + (k + 1) * n] == unit {
                k += 1;
            }
            if k >= 4 {
                let mut out: Vec<&str> = words[..i + n].to_vec();
                out.push("[…]");
                out.extend_from_slice(&words[i + k * n..]);
                return Some(out.join(" "));
            }
            i += 1;
        }
    }
    None
}

/// Checks the segments in place; returns the flags for the whole transcript.
pub fn check(segments: &mut Vec<Segment>) -> Vec<String> {
    let mut flags: Vec<String> = vec![];
    let add = |f: &str, flags: &mut Vec<String>| {
        if !flags.iter().any(|x| x == f) {
            flags.push(f.to_string());
        }
    };
    for s in segments.iter_mut() {
        let t = norm(&s.text);
        if t.is_empty() {
            continue;
        }
        if CREDITS.iter().any(|c| t.contains(c)) {
            s.flags.push(format!("removed-credits: {}", s.text.trim()));
            s.text.clear();
            add("removed-credits", &mut flags);
            continue;
        }
        if t == "you" || t == "you." || only_punct(&t) {
            s.flags.push(format!("removed-filler: {}", s.text.trim()));
            s.text.clear();
            add("removed-filler", &mut flags);
            continue;
        }
        // A lone phrase of thanks over a long piece (dial tone, music: measured 26 s → "Thank
        // you.") is made up; spoken, it takes one or two seconds.
        if THANKS.contains(&t.as_str())
            && (s.no_speech.is_some_and(|p| p >= 0.4) || s.end - s.start > 4.0)
        {
            s.flags.push(format!("removed-thanks: {}", s.text.trim()));
            s.text.clear();
            add("removed-thanks", &mut flags);
            continue;
        }
        if let Some(c) = collapse_repetition(&s.text) {
            s.flags.push("repetition".into());
            s.text = c;
            add("repetition", &mut flags);
        }
        let dur = (s.end - s.start).max(0.5);
        let chars = s.text.chars().filter(|c| !c.is_whitespace()).count() as f64;
        if chars / dur > 30.0 {
            s.flags.push("too-much-text".into());
            add("too-much-text", &mut flags);
        }
        if s.no_speech.is_some_and(|p| p >= 0.6) {
            s.flags.push("doubtful-speech".into());
            add("doubtful-speech", &mut flags);
        }
    }
    segments.retain(|s| !s.text.trim().is_empty() || !s.flags.is_empty());
    flags
}

/// Text of the checked segments (removed ones left out).
pub fn text(segments: &[Segment]) -> String {
    segments
        .iter()
        .map(|s| s.text.trim())
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(t: &str, ns: Option<f64>) -> Segment {
        Segment {
            start: 0.0,
            end: 5.0,
            text: t.into(),
            no_speech: ns,
            flags: vec![],
        }
    }

    #[test]
    fn removes_known_failures_and_keeps_real_text() {
        let mut v = vec![
            seg("Untertitel im Auftrag des ZDF, 2021", None),
            seg(" you", None),
            seg("...", None),
            seg("Vielen Dank.", Some(0.7)),
            Segment {
                start: 0.0,
                end: 1.5,
                text: "Danke.".into(),
                no_speech: Some(0.05),
                flags: vec![],
            },
            Segment {
                start: 0.0,
                end: 26.0,
                text: "Thank you.".into(),
                no_speech: Some(0.0),
                flags: vec![],
            },
            seg("Das Auto ist in der Garage", None),
        ];
        let f = check(&mut v);
        assert!(f.contains(&"removed-credits".to_string()));
        assert!(f.contains(&"removed-filler".to_string()));
        assert!(f.contains(&"removed-thanks".to_string()));
        // A short "Danke." stays, the 26-second "Thank you." goes.
        assert_eq!(text(&v), "Danke. Das Auto ist in der Garage");
        let mut r = vec![seg(
            "ich komme ich komme ich komme ich komme ich komme morgen",
            None,
        )];
        check(&mut r);
        assert_eq!(text(&r), "ich komme […] morgen");
        assert_eq!(r[0].flags, vec!["repetition".to_string()]);
    }
}
