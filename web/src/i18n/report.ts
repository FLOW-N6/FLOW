// Report texts for the server (`crates/flown6-view/src/report.rs`): the report is built in the
// language of the UI, so the request carries the translations of its fixed texts and of the
// category names (English source → translation). PDF and DOCX both use them: the PDF writer
// renders every script with the system fonts (ADR 0068). `lang` lets the PDF pick the CJK fonts
// (Japanese, Korean, Traditional/Simplified Chinese glyph forms of Han characters).

import { backend as categories } from "./dict/core";
import { backend as reportTexts } from "./dict/report";
import { getLang, lookup } from "./index";

/** Report texts that live in other dictionaries (shared with the UI). */
// "Comment" and "Bookmarks": names of the built-in tags in the report headings.
const REPORT_SHARED = ["no time", "Report – {case}", "(no conversation)", "deleted", "Comment", "Bookmarks"];

export function reportLabels(): { labels: Record<string, string>; lang: string } {
  const lang = getLang();
  if (lang === "en") return { labels: {}, lang };
  const keys = [...Object.keys(reportTexts), ...REPORT_SHARED, ...Object.keys(categories)];
  const labels: Record<string, string> = {};
  for (const k of keys) labels[k] = lookup(k) ?? k;
  return { labels, lang };
}
