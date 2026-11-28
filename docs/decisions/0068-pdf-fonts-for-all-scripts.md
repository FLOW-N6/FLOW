# 0068 – PDF reports in every script

Date: 2026-11-15 · Status: accepted · extends: 0066 (languages, reports)

## Context

The PDF report writer (`crates/flown6-view/src/report.rs`) wrote PDFs by hand with the standard
font Helvetica and WinAnsi encoding: every character outside Latin-1 became `?`. That hit the report's
own labels in 20 of the 25 UI languages (ADR 0066 worked around it by sending English `labelsPdf`)
and, worse, case data: chat messages and names in Cyrillic, Arabic, Indic scripts, CJK or Korean
were unreadable in the PDF. The DOCX path was fine because Word renders every script itself.

Requirements: every script of the UI languages, including RTL with joined forms (Arabic, Persian,
Urdu) and complex shaping (Devanagari, Bengali, Telugu, Tamil); searchable and copyable text; no
bundled font families (a Noto bundle would add 20–40 MB, ADR 0066); reports with thousands of entries
stay fast.

## Decision

### PDF library: krilla

The PDF is written with **krilla** (typst's PDF crate, MIT/Apache-2.0, pure Rust) instead of
extending the hand-written writer. krilla does the risky parts: font subsetting (`subsetter`) for
TrueType *and* CFF outlines (Noto CJK and Source Han are CFF in `.ttc` collections), CIDFontType2/
CIDFontType0 with Identity-H encoding, `/W` widths, a ToUnicode CMap per subset, `/ActualText`
spans for clusters that do not map glyph-by-glyph (Indic conjuncts, ligatures), `/ReversedChars`
marks for RTL runs, colour/emoji glyphs and JPEG pass-through (DCTDecode, unchanged bytes). Writing
all of that by hand would be several hundred lines of format code with little test coverage on
real fonts. Each used font is embedded once per document as a subset; a typical multi-script page
grows by tens of KB, not by the font size.

krilla is used with `default-features = false` plus `raster-images` (JPEG reader) and
`simple-text` (pulls in rustybuzz, which we use anyway). No PDF/A validation profile is switched on:
krilla's validators reject documents with `.notdef` glyphs, which a report with an uncovered
character must still produce. Metadata: title and creator (`FLOW`), XMP, PDF 1.7.

### Text layout (`crates/flown6-view/src/report/pdf.rs`)

krilla only places glyphs; layout is ours:

1. **Clean.** Control characters and U+2028/2029 become spaces: one paragraph per block.
2. **Bidi.** `unicode-bidi` (`ParagraphBidiInfo`, auto base direction from the first strong
   character). Pure-LTR text skips the rest of the bidi work.
3. **Font per character.** The first face in the fallback chain that has a glyph. Combining
   marks, ZWJ/ZWNJ and variation selectors (`Inherited`) stay with their base character's face;
   spaces and punctuation (`Common`) stay in the current face if it has them, so runs do not break
   at every space.
4. **Segments.** Split where the face, the script (`unicode-script`) or the bidi direction
   changes; each segment is shaped with **rustybuzz** with explicit direction and script.
5. **Line breaking.** UAX #14 break opportunities (`unicode-linebreak`; covers CJK without spaces)
   and greedy filling on the **shaped** advances; trailing spaces do not count. A word longer than
   the line breaks between clusters.
6. **Visual order.** Per line `visual_runs` (rule L2); RTL runs take their segments in reverse
   order, and rustybuzz already returns RTL glyphs in visual order.
7. **Alignment.** RTL paragraphs are right-aligned in their column, except chat bubbles: their left
   edge (indent) is what shows incoming vs. outgoing, so they stay left-aligned.

The layout is unchanged otherwise: title, meta, headings, items, details, chat bubbles left/right,
thumbnails (at most 150 × 110 pt) with caption, footer "Page {page} of {total}" (now right-aligned
at the margin, since translations differ in length). Pages are laid out first and drawn second, so
the footer knows the total.

### Fonts: system fonts, per-character fallback

No font is bundled. **fontdb** (MIT) scans the system font directories once per process:

- Windows: `%SYSTEMROOT%\Fonts` and the per-user font folders (`AppData\Local\Microsoft\Windows\Fonts`, `…\Roaming\…`).
- macOS: `/Library/Fonts`, `/System/Library/Fonts`, downloadable `AssetsV2` fonts, `~/Library/Fonts`.
- Linux: fontconfig's directories, else `/usr/share/fonts`, `/usr/local/share/fonts`, `~/.local/share/fonts`.
- Additionally every directory in the environment variable `FLOWN6_FONT_DIRS` (path list).

The fallback chain is a list of preferred families (Latin base first: Segoe UI, Arial, Helvetica
Neue, Liberation Sans, DejaVu Sans, Noto Sans, …; then Tahoma/Noto Arabic/Geeza Pro, Nirmala UI/
Noto and Kohinoor/Sangam/Lohit Indic fonts, Microsoft YaHei/JhengHei, Yu Gothic, Meiryo, Malgun
Gothic, PingFang, Hiragino, Apple SD Gothic Neo, Noto CJK, WenQuanYi, …, Leelawadee UI, Ebrima,
Segoe UI Symbol/Emoji, Arial Unicode MS), followed by **every other installed face** (upright and
closest weight first). Bold styles use the bold face of each family where one exists. Coverage of
faces not loaded yet is checked on the memory-mapped file; a face is read into memory only when
first used. Loaded faces and character → face decisions are cached for the process (so the first
report pays for discovery: < 10 ms on Linux, about 1 s for ~750 Windows fonts; later
reports nothing). A character no installed font has is drawn as `.notdef` of the base font but
still carries its text (ToUnicode/ActualText), so it stays searchable.

**CJK locale.** Han characters look different in Simplified Chinese, Traditional Chinese,
Japanese and Korean fonts. The UI sends its language with the report request (`lang`, from
`reportLabels()` in `web/src/i18n/report.ts`); for CJK characters (Han, kana, Hangul, Bopomofo,
CJK punctuation, full-width forms) the fonts of that locale are tried before the chain:
`ja` → Yu Gothic UI, Yu Gothic, Meiryo, Noto Sans CJK JP, Hiragino; `zh-Hant` → Microsoft JhengHei,
Noto Sans CJK TC, PingFang TC; `ko` → Malgun Gothic, Noto Sans CJK KR, Apple SD Gothic Neo; every
other language (zh-Hans included) → Microsoft YaHei, Noto Sans CJK SC, PingFang SC. The case data
carries no language, so a Japanese chat in a report made with a German UI shows Chinese glyph
forms; that is the best available without per-record language detection.

**Fallback.** If no installed font covers basic Latin (or krilla fails), the old Helvetica/WinAnsi
writer produces the report and a warning is logged — a report is always produced. No Latin font is
embedded in the binary for this.

### Request: `labelsPdf` ignored

PDF and DOCX are built from one document in the UI language (`labels`). The server still accepts
`labelsPdf` from older UIs but ignores it; `web/src/i18n/report.ts` no longer sends it and the
WinAnsi check is gone.

### Performance

Measured (release, ~750 Windows fonts): 5 000 entries mixing Cyrillic, Arabic, CJK and
Devanagari, 109 pages, 360 KB: 1.8 s for the first report (font discovery and loading), 0.2 s for
each further one.

### Tests

`report::pdf::tests` use a tiny generated test font (`crates/flown6-view/tests/fixtures/report-test-font.ttf`,
16 KB, rectangle glyphs, generated by `make_report_test_font.py`, part of FLOW) so they do not depend
on installed fonts (two further 1 KB fonts named like Yu Gothic and Malgun Gothic check the CJK
locale choice): the PDF with Cyrillic, Greek, Arabic, Devanagari, CJK and Korean text has
CIDFontType2/Identity-H/ToUnicode/FontFile2 and a subset name tag, and the text decoded through the
ToUnicode maps round-trips; line breaking stays within the width and RTL runs are reordered; without
fonts the Helvetica fallback still yields a readable Latin report. The decoder
(`tests/support/pdf_text.rs`) is shared with the integration tests, which check report texts in
the PDF through it instead of searching the raw bytes.

## Consequences

- Reports render every script the machine has fonts for. Windows (the main platform) ships fonts
  for all 25 UI languages; minimal Linux installations may lack CJK/Indic fonts (install Noto, or
  point `FLOWN6_FONT_DIRS` at a font folder).
- Han glyph forms follow the report's UI language, not the language of each record (see "CJK
  locale"); detecting the language of case data is a possible later step.
- Shaping is per segment; a line break does not re-shape (fine for the scripts in question, since
  breaks happen at spaces or between CJK characters).
- The Arabic/Indic test font has no GSUB tables: joining and conjuncts are verified only with real
  system fonts (manually, Windows fonts: Segoe UI, Nirmala UI, Microsoft YaHei, Malgun Gothic).
- New dependencies: krilla, rustybuzz, fontdb, unicode-bidi, unicode-linebreak, unicode-script
  (and their dependencies skrifa/read-fonts/write-fonts, subsetter, pdf-writer, xmp-writer,
  ttf-parser, zune-jpeg, …), all MIT/Apache-2.0/Zlib/Unicode-3.0; recorded in THIRD_PARTY_LICENSES.

## Addendum 2026-11-26: plurals and right-to-left reports

- **Plural forms.** The labels the UI sends are its dictionary entries, which for languages with
  more forms than English hold ICU plural blocks (`{n, plural, one {# запись} few {# записи} many
  {# записей} other {# записи}}`). The report printed them raw, so a Russian, Polish, Ukrainian or
  Arabic reader did not learn how many records were left out. `report::Options::tr` now expands
  them like the UI (`=n` first, then the CLDR cardinal category of the report language `lang`,
  then `other`; `#` is the number); the integer rules of the 25 UI languages are in
  `report/text.rs`.
- **Values in right-to-left text.** In an Arabic, Persian or Urdu report a hash, an ISO time, a
  path or JSON inserted into a translated sentence was reordered by the bidi algorithm (digits
  and punctuation are weak or neutral). Inserted values are now wrapped in first-strong isolates
  (U+2068 … U+2069) when the report language or the value is right to left; chat heads and the
  "time · type" lines likewise. The PDF writer uses the isolates for the bidi levels but gives
  them no glyph and no place in the text layer, so a hash copied from the report is the hash.
  DOCX paragraphs whose first strong character is right to left get `w:bidi`; isolates stay only
  in paragraphs with right-to-left text (Word honours them), elsewhere they are left out.

## Addendum 2026-11-27: characters without a font, missing UI fonts

No fonts are bundled (decision: document and detect; fallback fonts only as an optional
download later, like ffmpeg in ADR 0074, if minimal Linux workstations become a target).

- **Counted and named.** Before laying out a PDF, every printed character that needs a glyph
  (not whitespace, controls, bidi or format controls, combining marks) is looked up in the font
  book; those no installed face covers are counted (`report::Uncovered`: occurrences, distinct
  characters, the first 12). With any, a bold line under the title says how many and names them
  as code points (`U+8BC1, U+636E, …`; the characters themselves would print as boxes), in the
  report language, or in English when the translated line would itself need a missing font. The
  Helvetica fallback counts what it prints as `?` and writes the same line.
- **API.** `POST /api/reports` answers `uncoveredChars`, `uncoveredSample` and
  `uncoveredCodePoints` besides `id` when the PDF has such characters; FLOW Explore's "Report
  created" message turns into a warning naming them.
- **Text layer.** Missing characters are drawn with the .notdef box of the Latin base face, which
  is glyph 0 for all of them, so the font's ToUnicode map can name only one character for it and
  every other box lost its text. Each laid-out run of such characters is now one cluster: the
  PDF gives it one `ActualText` with exactly its characters (krilla spans multi-glyph clusters),
  so copying "证据" from a report on a machine without CJK fonts yields "证据".
- **UI.** When the script of the UI language has no installed font (letters of the language's
  own name drawn on a canvas in the UI font look like the drawing of a character no font has:
  same width and pixels, or nothing drawn), a one-line notice in English says so and how to fix
  it (install a font such as Noto and reload). It can be closed for the browser session.
