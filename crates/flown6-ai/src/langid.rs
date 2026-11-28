//! Language of a text (ADR 0071): decides whether a chat text needs a translation and tells the
//! service the source language. `whatlang` (trigram statistics, about 70 languages, no model to
//! download). Short texts are unreliable: below [`MIN_RELIABLE`] characters the result only counts
//! as a hint.

/// Below this many letters a detection is only a hint.
pub const MIN_RELIABLE: usize = 20;

#[derive(Debug, Clone, PartialEq)]
pub struct Detected {
    /// ISO 639-1 (or 639-3 if there is no two-letter code).
    pub lang: String,
    pub confidence: f64,
    pub reliable: bool,
}

/// ISO 639-3 → 639-1 for the languages of `whatlang`.
fn iso1(code3: &str) -> &str {
    match code3 {
        "epo" => "eo",
        "eng" => "en",
        "rus" => "ru",
        "cmn" => "zh",
        "spa" => "es",
        "por" => "pt",
        "ita" => "it",
        "ben" => "bn",
        "fra" => "fr",
        "deu" => "de",
        "ukr" => "uk",
        "kat" => "ka",
        "arb" | "ara" => "ar",
        "hin" => "hi",
        "jpn" => "ja",
        "heb" => "he",
        "yid" => "yi",
        "pol" => "pl",
        "amh" => "am",
        "jav" => "jv",
        "kor" => "ko",
        "nob" => "nb",
        "dan" => "da",
        "swe" => "sv",
        "fin" => "fi",
        "tur" => "tr",
        "nld" => "nl",
        "hun" => "hu",
        "ces" => "cs",
        "ell" => "el",
        "bul" => "bg",
        "bel" => "be",
        "mar" => "mr",
        "kan" => "kn",
        "ron" => "ro",
        "slv" => "sl",
        "hrv" => "hr",
        "srp" => "sr",
        "mkd" => "mk",
        "lit" => "lt",
        "lav" => "lv",
        "est" => "et",
        "tam" => "ta",
        "vie" => "vi",
        "urd" => "ur",
        "tha" => "th",
        "guj" => "gu",
        "uzb" => "uz",
        "pan" => "pa",
        "aze" => "az",
        "ind" => "id",
        "tel" => "te",
        "pes" => "fa",
        "mal" => "ml",
        "ori" => "or",
        "mya" => "my",
        "nep" => "ne",
        "sin" => "si",
        "khm" => "km",
        "tuk" => "tk",
        "aka" => "ak",
        "zul" => "zu",
        "sna" => "sn",
        "afr" => "af",
        "lat" => "la",
        "slk" => "sk",
        "cat" => "ca",
        "tgl" => "tl",
        "hye" => "hy",
        other => other,
    }
}

/// Language of `text`, or `None` if nothing can be said (digits, emoji, links only).
pub fn detect(text: &str) -> Option<Detected> {
    let letters = text.chars().filter(|c| c.is_alphabetic()).count();
    if letters < 2 {
        return None;
    }
    let info = whatlang::detect(text)?;
    Some(Detected {
        lang: iso1(info.lang().code()).to_string(),
        confidence: info.confidence(),
        reliable: info.is_reliable() && letters >= MIN_RELIABLE,
    })
}

/// Name of the method for the provenance.
pub const DETECTOR: &str = "whatlang-0.18";

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    #[test]
    fn detects_common_languages() {
        let d = super::detect("Das Treffen findet morgen um acht Uhr am Bahnhof statt.").unwrap();
        assert_eq!(d.lang, "de");
        let d = super::detect("Нам нужно встретиться завтра утром у вокзала.").unwrap();
        assert_eq!(d.lang, "ru");
        assert!(super::detect("😀 12:30 !!").is_none());
        assert!(super::detect("ok").is_none_or(|d| !d.reliable));
    }
}
