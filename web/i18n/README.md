# Translations

The UI speaks 25 languages: the 20 most spoken languages of the world plus those that forensic
organisations commonly work in (Traditional Chinese, Ukrainian, Persian, Polish, Dutch, Italian).
English is the default. Except English and German, all translations are machine-generated (by
Claude) and the UI says so in the help of the language picker.

## Where texts live

| What | Where |
| --- | --- |
| English source text (the key) | in the code: `t("…")`, `tn(n, "…", "…")`, server messages via `ts()` |
| German, French, Italian, Spanish | `web/src/i18n/dict/*.ts` (bundled; `{ de, fr, it, es }` per English key) |
| All other languages | `web/public/i18n/<code>.json` — `{ "<key>": "<translation>" }`, loaded on demand |
| Help (tooltips + help panel) | `web/public/help/<code>.json` — `en.json` is the source |
| Glossary per language | `web/i18n/glossary/<code>.json` |

A missing translation falls back to English. `npm run i18n` checks keys and placeholders and prints
the coverage of every JSON language.

## Adding or updating translations

1. `node scripts/i18n-todo.mjs <code> todo.json` — everything the language still lacks, with English
   source and the UI area as context.
2. Translate (following the glossary and the rules below) into a chunk `{ "<key>": "<translation>" }`.
3. `node scripts/i18n-merge.mjs <code> chunk.json` — validates placeholders and merges, sorted.

Help texts: same with `--help` (keys from `public/help/en.json`).

## Rules

- **Translate from English** (the key). The German translation in `src/i18n/dict` can serve as a
  second opinion on what a control does.
- **Placeholders** `{name}` stay exactly as they are; their order may change. Keep `…`, `·`, `→`,
  keyboard shortcuts, file extensions, units, SQL and code fragments.
- **Never translate**: product names (FLOW, FLOW Acquire, FLOW Process, FLOW Explore, FLOW Identify, FLOW
  Orchestrator, flowN6), format and standard names (E01, AFF4, AD1, SQLite, plist, JSON,
  SHA-256, MD5, BitLocker, LUKS, NTFS, APFS, VSS, USN, MFT, WAL, EXIF, GPS …), app and OS names.
- **Forensic terms** follow the glossary of the language: translated, transliterated, or kept in
  English — whatever practitioners in that language actually use in their tools and reports. Where
  there is no established term, keep the English one. The same term is always rendered the same way.
- **Register**: like professional software in that language (the Microsoft style guide of the
  language is a good reference): concise labels, buttons as verbs, polite but not chatty.
- **Plurals.** `tn()` chooses between the English singular and plural key; a translation may contain
  an ICU plural block for languages with more forms, resolved with the CLDR rules of the language:
  `{n, plural, one {# plik} few {# pliki} many {# plików} other {# pliku}}` (`=0`, `=1` … for exact
  numbers, `#` = the number). Use it wherever a count is part of the text instead of count-neutral
  wording.
- **Digits** stay Latin (0–9) in all languages; dates and numbers are formatted by the code.
- **Right-to-left** languages (Arabic, Persian, Urdu): write normal RTL text; the layout is not
  mirrored, and paths, hashes and timestamps stay left-to-right by themselves.
- **Chinese**: Simplified (`zh-Hans`, mainland usage) and Traditional (`zh-Hant`, Taiwan usage) are
  separate translations with their own terminology, not a character conversion.
- **Portuguese** is Brazilian Portuguese.

## Glossary terms

Every language has `glossary/<code>.json`: `{ "<English term>": "<rendering>" }`. The rendering is
the translated term, a transliteration, or the English term itself. Terms:

acquisition, logical acquisition, physical acquisition, live system, image (disk image), imaging,
image file, segment, case, case file, exhibit, evidence, examiner, chain of custody, hash, hash
value, hash set, hash list, verify, verification, carving, carved, slack space, file slack,
unallocated space, deleted, recovered, file system, partition, volume, sector, block, cluster,
write blocker, software write block, mount, unlock, recovery key, key file, encrypted, decryption,
keychain, timeline, timestamp, time zone, created, modified, accessed, changed, artifact, record,
category, source, provenance, description (parser description in the catalog), catalog, parser,
extraction, processing, run, job, queue, pipeline, node, orchestrator, pairing, hub, contribution,
viewer, tag, bookmark, comment, note, report, export, import, portable case, sidecar, filter,
keyword search, regular expression, hit, list (watch list), match, duplicate, near-duplicate,
thumbnail, preview, gallery, filmstrip, media, attachment, conversation, message, contact, call,
location, geolocation, cell site, Wi-Fi network, relation, graph, metadata, extension mismatch,
hidden data, alternate data stream, registry, registry hive, event log, prefetch, shellbags,
shimcache, jump list, shortcut (LNK), journal, shadow copy, browser history, cookie, download,
memory (RAM), volatile data, budget (resource limit), damaged, repair, agent (AI agent), prompt,
consent, language model, settings, defaults.

## Help texts (tooltips and help articles)

`public/help/en.json` is the source: `tip:<key>` (one or two sentences explaining a control) and
`doc:<topic>` (a Markdown article). Every language — German, French, Italian and Spanish included —
has `public/help/<code>.json` with the same keys.

1. `node scripts/i18n-todo.mjs --help <code> todo.json` — missing help texts, one per line.
2. Translate into chunks `{ "<key>": "<translation>" }` — keys exactly as in the todo file.
3. `node scripts/i18n-merge.mjs --help <code> chunk.json`.

Rules on top of the ones above:
- Keep the Markdown structure exactly: `#`/`##`/`###` headings, lists, tables (same number of
  columns, keep the `| --- |` line), **bold**, `code` and links. Only these are rendered.
- Links `[text](help:<topic>)`: translate the text, never the target.
- `code` spans (file names, paths, commands, values) stay unchanged.
- **Bold UI labels** must read exactly as the control in that language. Look them up:
  `node scripts/i18n-label.mjs <code> "Settings" "Merge duplicates"`. If a label is not found (not a
  UI label), translate normally.
- Keyboard keys (F1, Ctrl+K, Esc, Enter …) stay as they are.
- Same glossary as the UI; the articles are documentation for examiners: clear, complete, natural
  prose in the target language — not word-for-word.
