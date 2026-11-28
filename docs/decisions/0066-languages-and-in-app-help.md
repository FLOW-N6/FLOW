# 0066 – 25 UI languages and in-app help

Date: 2026-11-15 · Status: accepted · extends: 0062 (default settings, English default)

## Context

FLOW is used by forensic organisations worldwide. The UI offered English, German, French, Italian
and Spanish; there was no user documentation inside the program. Requirements: the languages that
forensic organisations work in (the ~20 most spoken languages plus Traditional Chinese and
Ukrainian), machine-translated; a complete user documentation that stays out of the way; GUI and
reports translated, CLI and catalog not. English is the default and the repo language.

## Decision

### Languages

25 languages: en, de, fr, it, es, pt (Brazil), nl, pl, tr, id, vi, ru, uk, ar, fa, ur, hi, mr, bn,
te, ta, zh-Hans (mainland), zh-Hant (Taiwan), ja, ko. The list exists twice: `LANGS` in
`web/src/i18n/index.ts` and in `crates/flown6-view/src/launcher.rs` (settings validation).

- **Source language and storage.** The key in the code (`t("…")`) is the English source text and
  the English UI. de/fr/it/es are bundled dictionaries `web/src/i18n/dict/*.ts` (`{ de, fr, it, es }`
  per English key). All other languages are `web/public/i18n/<code>.json` (`{ key: translation }`),
  fetched when chosen and loaded before the first render (`ready()`), so a stored language does not
  flash in English. A missing entry falls back to English. (Until 2026-11-15 the keys were German;
  the switch re-keyed all dictionaries, JSON tables and help files once. Server texts in older logs
  and run reports are still German: `ts()` recognises them through the German column.)
- **Static HTML export** (`flowN6 export --format html`) embeds every `i18n/*.json` and
  `help/*.json` as `<script type="application/json" id="flown6-i18n-<code>">` — the offline viewer
  never fetches and its CSP forbids it anyway.
- **Quality.** Except en and de, translations are machine-generated; the help panel says so. Each
  language has a glossary (`web/i18n/glossary/<code>.json`) that fixes how forensic terms are
  rendered: translated, transliterated, or kept in English where practitioners use the English term
  (e.g. carving, slack, hash in many languages). Rules and workflow: `web/i18n/README.md`.
- **Tooling.** `scripts/i18n-todo.mjs <code>` lists missing texts with English source and context;
  `scripts/i18n-merge.mjs <code> <chunk>` validates placeholders and surrounding whitespace and
  merges sorted. `npm run i18n` prints the coverage of every JSON language and fails on placeholder
  errors; missing texts only warn, so new UI strings never block other work.
- **Numbers and dates.** Every locale uses Latin digits (`-u-nu-latn`): timestamps, hashes and
  counts read the same everywhere. Month abbreviations come from `Intl` for the new languages.
- **Plurals.** `tn()` picks the English singular/plural key; a translation may contain an ICU plural
  block (`{n, plural, one {…} few {…} many {…} other {…}}`, `=0` …, `#`), resolved with
  `Intl.PluralRules` of the display language. Polish, Russian, Ukrainian and Arabic use it for their
  count texts; other languages use it where needed.
- **Right-to-left** (ar, fa, ur): the layout is **not** mirrored — usual for data-heavy expert tools
  and avoids breaking timeline, hex view and tables. Text elements get `unicode-bidi: plaintext`,
  so labels read RTL while paths, hashes and timestamps stay LTR; code/inputs are isolated. Help
  articles and tooltips are set fully RTL.
- **Fonts.** Inter covers Latin only; other scripts fall back to the system fonts (all present on
  Windows). No bundled Noto fonts (would add 20–40 MB).

### Reports

The PDF/DOCX report is built by the server (`report.rs`) but in the UI language: the request
carries the translations of the report's fixed texts and of the category names (`labels`,
`web/src/i18n/report.ts`; dictionary `dict/report.ts`). PDF and DOCX are both in the chosen
language: the PDF writer embeds subsets of the system fonts with per-character fallback, shaping
and bidi, so it renders every script — the report's labels and non-Latin case data alike (ADR
0068). The former English `labelsPdf` (Helvetica/WinAnsi could not show non-Latin scripts) is no
longer sent and is ignored by the server.

### In-app help

- **Tooltips.** A global help layer (`web/src/help/HelpLayer.tsx`) explains controls after a short
  hover delay. Components need no change: a control is identified by its label (`data-help`,
  `aria-label`, `title`, text), the label is mapped back to its i18n key (`keyOf`, recorded by
  `t()`), and `tip:<key>` in `web/public/help/<code>.json` holds the explanation. While shown, the
  native `title` tooltip is suppressed and its text is the first line of ours. Can be switched off
  in the help panel (per browser).
- **Help panel.** A quiet “?” in the viewer rail and the launcher header, or F1, opens a side panel
  with the article for the program/view in front (`setHelpContext`) and a table of contents.
  Articles are `doc:<topic>` Markdown (small safe subset, rendered as elements, `help:` links).
  Topics are listed in `web/src/help/index.ts`.
- **Languages.** `help/en.json` is the source, written from the code and the ADRs; all other
  languages are translated like the UI (`i18n-merge.mjs --help`).

## Consequences

- New UI strings need entries in the bundled dictionaries (de/fr/it/es); the other 20 languages
  show English until `i18n-todo`/`i18n-merge` fills them.
- New controls get a tooltip by adding `tip:<key>` to `help/en.json` (and translations); new views
  get a topic in `help/index.ts` and a `doc:` article.
- Server messages (Rust) are English and must match a dictionary key exactly (or as a pattern);
  `npm run i18n` checks every UI-facing literal of `crates/flown6-view/src`.
