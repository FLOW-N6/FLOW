// Check of pure UI rules without a browser: the address of the Explore state (decision R9), the
// search that has nothing searchable (R4), the filter panel on narrow windows (uiglobal F9) and the
// check for missing fonts (uiglobal F11).
// Usage: npm run check
import { buildHash, isNewStep, navParam, pageAddress, parseHash, parseNav, getUrlRecord, setUrlRecord, subscribeUrlRecord } from "../src/urlState.ts";
import { searchable, searchWords } from "../src/search.ts";
import { autoCollapses, AUTO_COLLAPSE_BELOW } from "../src/filterLayout.ts";
import { missingGlyphs, scriptSample, type Painter } from "../src/fontCheck.ts";
import { bundleFile, firstFrame, reportOf } from "../src/diag.ts";

let failed = 0;
const eq = (a: unknown, b: unknown, m: string) => {
  if (JSON.stringify(a) !== JSON.stringify(b)) {
    failed += 1;
    console.error("FAIL", m, JSON.stringify(a), JSON.stringify(b));
  }
};

const ALL = { group: "all", category: null, description: null };

// ---------------------------------------------------------------- address (R9)
{
  // Defaults leave the hash empty.
  eq(buildHash({ view: "data", nav: ALL, q: "", r: null }), "", "empty hash");
  eq(parseHash(""), { view: "data", nav: ALL, q: "", r: null }, "parse empty");
  eq(parseHash("#"), { view: "data", nav: ALL, q: "", r: null }, "parse #");
  // Round trip with every part, also with characters that need encoding.
  const nav = { group: "communication", category: "kind:image", description: "ios/whatsapp/messages", app: "WhatsApp & Co" };
  const s = { view: "timeline" as const, nav, q: "Kaffee & Hafen #1 = 100%", r: "r:ab/cd+ef" };
  const h = buildHash(s);
  eq(parseHash(h), s, "round trip");
  eq(h.startsWith("#v=timeline&c=communication/kind%3Aimage/ios%2Fwhatsapp%2Fmessages/WhatsApp%20%26%20Co&q="), true, `hash form ${h}`);
  // A category without description: trailing parts are left out; a description without category keeps the empty part.
  eq(navParam({ group: "media", category: "kind:video", description: null }), "media/kind%3Avideo", "nav category");
  eq(navParam({ group: "apps", category: null, description: "x/y" }), "apps//x%2Fy", "nav description only");
  eq(parseNav("apps//x%2Fy"), { group: "apps", category: null, description: "x/y" }, "parse description only");
  eq(navParam(ALL), null, "all has no c");
  // Unknown view, broken encoding: ignored, the rest still applies.
  eq(parseHash("#v=evil&q=%E0%A4%A&r=k1"), { view: "data", nav: ALL, q: "", r: "k1" }, "invalid parts ignored");
  eq(parseHash("#c=%ZZ&q=a"), { view: "data", nav: ALL, q: "a", r: null }, "invalid c");
  // The record link of ADR 0079 (`#r=` alone) still reads.
  eq(parseHash("#r=abc%3D").r, "abc=", "old record link");
  // New history step for view, selection or search; the open record only replaces the entry.
  const a = { view: "data" as const, nav: ALL, q: "", r: null };
  eq(isNewStep(a, { ...a, r: "k" }), false, "record replaces");
  eq(isNewStep(a, { ...a, q: "x" }), true, "search is a step");
  eq(isNewStep(a, { ...a, view: "files" }), true, "view is a step");
  eq(isNewStep(a, { ...a, nav: { group: "media", category: null, description: null } }), true, "selection is a step");
  // Never the access token (ADR 0086) in an address built here.
  eq(pageAddress("/case/1", "?t=secret&lang=de"), "/case/1?lang=de", "token removed");
  eq(pageAddress("/", "?t=secret"), "/", "token only");
  eq(pageAddress("/", ""), "/", "no query");
  // The open record: changes reach the subscribers once.
  const seen: (string | null)[] = [];
  const off = subscribeUrlRecord((r) => seen.push(r));
  setUrlRecord("k1");
  setUrlRecord("k1");
  setUrlRecord(null);
  off();
  setUrlRecord("k2");
  eq(seen, ["k1", null], "record subscribers");
  eq(getUrlRecord(), "k2", "record value");
}

// ---------------------------------------------------------------- unsearchable search (R4)
{
  eq(searchable(""), false, "empty search");
  eq(searchable("👍"), false, "emoji only");
  eq(searchable("👍 -- @ ..."), false, "punctuation only");
  eq(searchable("👍 ok"), true, "emoji and word");
  eq(searchable("2026"), true, "digits");
  eq(searchable("日本"), true, "CJK letters");
  eq(searchable("नमस्ते"), true, "Devanagari with marks");
  eq(searchWords(" a\u0000b  c "), ["a", "b", "c"], "control characters split");
}

// ---------------------------------------------------------------- filter panel on narrow windows (F9)
{
  const base = { width: 1280, open: true, pinned: false, keptOpen: false };
  eq(autoCollapses(base), true, "narrow window closes the panel");
  eq(autoCollapses({ ...base, width: AUTO_COLLAPSE_BELOW }), false, "wide enough");
  eq(autoCollapses({ ...base, pinned: true }), false, "pinned stays");
  eq(autoCollapses({ ...base, keptOpen: true }), false, "reopened this session stays");
  eq(autoCollapses({ ...base, open: false }), false, "already closed");
}

// ---------------------------------------------------------------- missing fonts (F11)
{
  eq(scriptSample("English"), [], "Latin needs no check");
  eq(scriptSample("Tiếng Việt"), [], "Vietnamese is Latin");
  eq(scriptSample("日本語"), ["日", "本", "語"], "Japanese sample");
  eq(scriptSample("हिन्दी"), ["ह", "न", "द"], "marks left out");
  // A painter where only Latin letters and "日" have glyphs; everything else is the box.
  const box = { width: 12, pixels: "0110" };
  const paint: Painter = (text) => (/^[A-Za-z]$/.test(text) || text === "日" ? { width: 10, pixels: `1-${text}` } : box);
  eq(missingGlyphs(["日", "本", "語"], "24px x", paint), ["本", "語"], "boxes found");
  eq(missingGlyphs(["日"], "24px x", paint), [], "all covered");
  // A system that draws nothing for a missing character.
  const blank: Painter = (text) => (text === "a" ? { width: 8, pixels: "1" } : { width: 0, pixels: "000" });
  eq(missingGlyphs(["本"], "24px x", blank), ["本"], "empty drawing counts as missing");
  // No painter result: nothing reported.
  eq(missingGlyphs(["本"], "24px x", () => null), [], "no canvas");
}

// ---------------------------------------------------------------- diagnostic reports (ADR 0090)
{
  const CANARY = "CANARY-7f3a";
  eq(bundleFile("http://flown6.localhost/assets/index-3f2a1b.js"), "index-3f2a1b.js", "bundle file");
  eq(bundleFile(`file:///C:/cases/${CANARY}/report.html`), undefined, "no page addresses");
  eq(bundleFile(undefined), undefined, "no file");
  const e = new TypeError(`cannot read ${CANARY}`);
  e.stack = `TypeError: cannot read ${CANARY}
    at f (http://flown6.localhost/assets/index-3f2a1b.js:12:345)`;
  eq(firstFrame(e.stack), { file: "index-3f2a1b.js", line: 12, col: 345 }, "first frame");
  const r = JSON.stringify(reportOf("rejection", e));
  eq(r.includes("CANARY") || r.includes("7f3a"), false, "no message in the report");
  eq(reportOf("error", CANARY).kind, "other", "non-errors");
}

console.log(failed ? `${failed} failed` : "ok");
process.exit(failed ? 1 : 0);
