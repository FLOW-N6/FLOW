//! Report texts in the reader's language: ICU plural blocks of the UI dictionaries
//! (`{n, plural, one {# entry} few {# entries} other {# entries}}`, see `web/src/i18n/index.ts`)
//! expanded with the CLDR plural rules of the report language, and inserted values isolated from
//! the surrounding text direction (Unicode bidi isolates), so a hash, a time or a path stays one
//! left-to-right unit inside an Arabic sentence.

/// First strong isolate … pop directional isolate: the value keeps its own direction (that of its
/// first strong character) and does not reorder the text around it.
const FSI: char = '\u{2068}';
const PDI: char = '\u{2069}';

/// Bidi controls the report writers leave out of the visible text and the text layer (they only
/// steer the ordering).
pub(crate) fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
    )
}

/// Whether the text contains a character of a right-to-left script.
pub(crate) fn has_rtl(s: &str) -> bool {
    s.chars().any(|c| {
        matches!(c as u32,
            0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF | 0x10800..=0x10FFF | 0x1E800..=0x1EFFF)
    })
}

/// Whether the report language is written right to left.
pub(crate) fn rtl_lang(lang: Option<&str>) -> bool {
    matches!(
        lang.map(|l| l.split(['-', '_']).next().unwrap_or(l)),
        Some("ar" | "fa" | "ur" | "he" | "yi" | "ps" | "sd" | "ug" | "dv")
    )
}

/// `value` wrapped in a first-strong isolate, if it can affect or be affected by right-to-left
/// text: in a right-to-left report always, otherwise only if the value itself is right to left.
pub(crate) fn isolate(value: &str, rtl_report: bool) -> String {
    if value.is_empty() || !(rtl_report || has_rtl(value)) {
        return value.to_string();
    }
    format!("{FSI}{value}{PDI}")
}

/// CLDR plural category of a non-negative integer in `lang` (cardinal rules; the counts of a
/// report are whole numbers). Languages of the UI (`web/src/i18n/index.ts`); others: one/other.
pub(crate) fn plural_category(lang: &str, n: u64) -> &'static str {
    let base = lang.split(['-', '_']).next().unwrap_or(lang);
    let (n10, n100) = (n % 10, n % 100);
    let slavic = |one_rule: bool| {
        if one_rule {
            "one"
        } else if (2..=4).contains(&n10) && !(12..=14).contains(&n100) {
            "few"
        } else {
            "many"
        }
    };
    // `many` of French, Spanish, Italian and Portuguese: whole millions (CLDR 42+).
    let million = n != 0 && n.is_multiple_of(1_000_000);
    match base {
        "ja" | "ko" | "zh" | "vi" | "id" | "th" | "ms" => "other",
        "ru" | "uk" | "be" => slavic(n10 == 1 && n100 != 11),
        "pl" => slavic(n == 1),
        "cs" | "sk" => match n {
            1 => "one",
            2..=4 => "few",
            _ => "other",
        },
        "ar" => match n {
            0 => "zero",
            1 => "one",
            2 => "two",
            _ if (3..=10).contains(&n100) => "few",
            _ if (11..=99).contains(&n100) => "many",
            _ => "other",
        },
        "he" => match n {
            1 => "one",
            2 => "two",
            _ => "other",
        },
        // i = 0 or n = 1
        "hi" | "bn" | "fa" | "gu" | "kn" | "zu" | "am" => {
            if n <= 1 {
                "one"
            } else {
                "other"
            }
        }
        "fr" | "pt" => match n {
            0 | 1 => "one",
            _ if million => "many",
            _ => "other",
        },
        "es" | "it" => match n {
            1 => "one",
            _ if million => "many",
            _ => "other",
        },
        _ => {
            if n == 1 {
                "one"
            } else {
                "other"
            }
        }
    }
}

/// Expands every `{name, plural, …}` block of `s`: the form for `=n`, else the CLDR category of
/// the value of `name` in `lang`, else `other`; `#` in the form becomes the value. A block whose
/// value is missing or not a number takes `other`; a malformed block stays as it is (like the UI).
pub(crate) fn expand_plurals(s: &str, args: &[(&str, String)], lang: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    loop {
        let Some((block_start, name, after)) = find_plural(rest) else {
            out.push_str(rest);
            return out;
        };
        out.push_str(&rest[..block_start]);
        let Some((forms, tail)) = parse_forms(after) else {
            out.push_str(&rest[block_start..]);
            return out;
        };
        let value = args
            .iter()
            .find(|(k, _)| *k == name)
            .map(|(_, v)| v.as_str());
        let n: Option<u64> = value.and_then(|v| {
            let digits: String = v.chars().filter(char::is_ascii_digit).collect();
            digits.parse().ok()
        });
        let pick = |key: &str| forms.iter().find(|(k, _)| *k == key).map(|(_, t)| *t);
        let form = n
            .and_then(|n| pick(&format!("={n}")).or_else(|| pick(plural_category(lang, n))))
            .or_else(|| pick("other"))
            .unwrap_or("");
        out.push_str(&form.replace('#', value.unwrap_or("#")));
        rest = tail;
    }
}

/// Finds `{name, plural,` in `s`: the offset of its `{`, the name and the text after `plural,`.
fn find_plural(s: &str) -> Option<(usize, &str, &str)> {
    let mut from = 0;
    while let Some(i) = s[from..].find('{') {
        let brace = from + i;
        let at = brace + 1;
        let name_len = s[at..]
            .find(|c: char| !(c.is_alphanumeric() || c == '_'))
            .unwrap_or(s.len() - at);
        let name = &s[at..at + name_len];
        if !name.is_empty()
            && let Some(after) = s[at + name_len..].strip_prefix(", plural,")
        {
            return Some((brace, name, after));
        }
        from = at;
    }
    None
}

/// `form {text} form {text} … }`: the forms and the text after the closing brace of the block.
type Forms<'a> = Vec<(&'a str, &'a str)>;

fn parse_forms(mut s: &str) -> Option<(Forms<'_>, &str)> {
    let mut forms = vec![];
    loop {
        s = s.trim_start_matches(' ');
        if let Some(tail) = s.strip_prefix('}') {
            return Some((forms, tail));
        }
        let key_len = s.find(|c: char| c.is_whitespace() || c == '{')?;
        let key = &s[..key_len];
        let valid = matches!(key, "zero" | "one" | "two" | "few" | "many" | "other")
            || key
                .strip_prefix('=')
                .is_some_and(|d| !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()));
        if !valid {
            return None;
        }
        s = s[key_len..].trim_start().strip_prefix('{')?;
        let mut depth = 1;
        let mut end = None;
        for (i, c) in s.char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(i);
                        break;
                    }
                }
                _ => {}
            }
        }
        let end = end?;
        forms.push((key, &s[..end]));
        s = &s[end + 1..];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plural_categories_follow_cldr() {
        let ru: Vec<_> = [1, 2, 5, 11, 21, 22, 25, 112, 0]
            .iter()
            .map(|n| plural_category("ru", *n))
            .collect();
        assert_eq!(
            ru,
            [
                "one", "few", "many", "many", "one", "few", "many", "many", "many"
            ]
        );
        assert_eq!(plural_category("uk", 3), "few");
        let pl: Vec<_> = [1, 2, 5, 21, 22, 112]
            .iter()
            .map(|n| plural_category("pl", *n))
            .collect();
        assert_eq!(pl, ["one", "few", "many", "many", "few", "many"]);
        let ar: Vec<_> = [0, 1, 2, 3, 10, 11, 99, 100, 102, 103]
            .iter()
            .map(|n| plural_category("ar", *n))
            .collect();
        assert_eq!(
            ar,
            [
                "zero", "one", "two", "few", "few", "many", "many", "other", "other", "few"
            ]
        );
        assert_eq!(plural_category("fr", 0), "one");
        assert_eq!(plural_category("fr", 2_000_000), "many");
        assert_eq!(plural_category("de", 0), "other");
        assert_eq!(plural_category("ja", 1), "other");
        assert_eq!(plural_category("zh-Hant", 1), "other");
        assert_eq!(plural_category("hi", 0), "one");
    }

    #[test]
    fn plural_blocks_expand_with_the_number() {
        let ru = "… ещё {n, plural, one {# запись не вошла} few {# записи не вошли} many {# записей не вошли} other {# записи не вошли}} в отчёт (не более {limit} на раздел)";
        let args = |n: &str| vec![("n", n.to_string()), ("limit", "1".to_string())];
        assert_eq!(
            expand_plurals(ru, &args("3"), "ru"),
            "… ещё 3 записи не вошли в отчёт (не более {limit} на раздел)"
        );
        assert_eq!(
            expand_plurals(ru, &args("1199999"), "ru"),
            "… ещё 1199999 записей не вошли в отчёт (не более {limit} на раздел)"
        );
        let ar = "{n, plural, zero {لا رسائل} one {رسالة واحدة} two {رسالتان} few {# رسائل} many {# رسالة} other {# رسالة}} · {last}";
        assert_eq!(
            expand_plurals(ar, &[("n", "2".into())], "ar"),
            "رسالتان · {last}"
        );
        assert_eq!(
            expand_plurals(ar, &[("n", "5".into())], "ar"),
            "5 رسائل · {last}"
        );
        // Exact matches first; missing value: `other`; malformed: unchanged.
        assert_eq!(
            expand_plurals(
                "{n, plural, =0 {none} other {# x}}",
                &[("n", "0".into())],
                "en"
            ),
            "none"
        );
        assert_eq!(
            expand_plurals("{n, plural, one {a} other {b}}", &[], "en"),
            "b"
        );
        assert_eq!(
            expand_plurals("{n, plural, bogus {a}}", &[("n", "1".into())], "en"),
            "{n, plural, bogus {a}}"
        );
        assert_eq!(expand_plurals("no {n} block", &[], "en"), "no {n} block");
    }

    #[test]
    fn values_are_isolated_where_direction_matters() {
        assert_eq!(isolate("584aa88f", false), "584aa88f");
        assert_eq!(isolate("584aa88f", true), "\u{2068}584aa88f\u{2069}");
        assert_eq!(isolate("محمد", false), "\u{2068}محمد\u{2069}");
        assert!(rtl_lang(Some("ar")) && rtl_lang(Some("fa")) && !rtl_lang(Some("ja")));
        assert!(is_bidi_control('\u{2068}') && !is_bidi_control('a'));
    }
}
