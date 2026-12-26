// Check of pure UI rules without a browser: the address of the Explore state (decision R9), the
// search that has nothing searchable (R4), the filter panel on narrow windows (uiglobal F9) and the
// check for missing fonts (uiglobal F11).
// Usage: npm run check
import { buildHash, isNewStep, navParam, pageAddress, parseHash, parseNav, getUrlRecord, setUrlRecord, subscribeUrlRecord } from "../src/urlState.ts";
import { searchable, searchWords } from "../src/search.ts";
import { autoCollapses, AUTO_COLLAPSE_BELOW } from "../src/filterLayout.ts";
import { missingGlyphs, scriptSample, type Painter } from "../src/fontCheck.ts";
import { bundleFile, firstFrame, reportOf } from "../src/diag.ts";
import { callDirection, callOutcome } from "../src/calls.ts";
import { listPosition } from "../src/listPosition.ts";
import { tagUndo } from "../src/tagUndo.ts";
import { rawRange } from "../src/timeRange.ts";
import { nearPlace, otherNearPlace } from "../src/geo.ts";
import { blurDocxImages, buildDocxSrcDoc } from "../src/components/viewers/office/sanitize-docx.ts";
import { decodeText } from "../src/components/viewers/text-decode.ts";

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

// ---------------------------------------------------------------- undo of a tag change
{
  const two = ["r:a", "r:b"];
  // Only what the change altered: "a" had the tag before and keeps it.
  eq(tagUndo(two, 3, true, true, { all: false, changed: ["r:b", "r:b2"] }), { targets: ["r:b", "r:b2"], tagId: 3, on: true, duplicates: false }, "undo names the changed ones");
  eq(tagUndo(two, 3, true, true, { all: true, changed: null }), { targets: two, tagId: 3, on: true, duplicates: true }, "undo of everything asked for");
  eq(tagUndo(two, 3, true, false, { all: false, changed: [] }), null, "nothing changed, nothing to undo");
  eq(tagUndo(two, 3, false, false, undefined), { targets: two, tagId: 3, on: false, duplicates: false }, "server that does not say");
}

// ---------------------------------------------------------------- position in a list that changes
{
  const none = () => false;
  const all = () => true;
  eq(listPosition(4, -1, 10, all), { index: 4, prev: 3, next: 5, gap: null }, "loaded row");
  eq(listPosition(0, -1, 1, all), { index: 0, prev: -1, next: -1, gap: null }, "only row");
  eq(listPosition(-1, 4, 10, none), { index: 4, prev: 3, next: 5, gap: null }, "row scrolled out of memory");
  // Tagged under a tag filter: the next record stands at position 4 now.
  eq(listPosition(-1, 4, 9, all), { index: -1, prev: 3, next: 4, gap: 4 }, "row left the list");
  eq(listPosition(-1, 9, 9, all), { index: -1, prev: 8, next: -1, gap: 9 }, "last row left the list");
  eq(listPosition(-1, 0, 0, none), { index: -1, prev: -1, next: -1, gap: 0 }, "only row left the list");
  eq(listPosition(-1, -1, 9, all), { index: -1, prev: -1, next: -1, gap: null }, "unknown");
}

// ---------------------------------------------------------------- calls: direction and outcome
{
  const call = (d: Record<string, unknown>) => [callDirection(d), callOutcome(d)];
  eq(call({ direction: "Outgoing", outcome: "missed" }), ["outgoing", "missed"], "outgoing, not answered");
  eq(call({ direction: "Outgoing", outcome: "rejected" }), ["outgoing", "rejected"], "outgoing, rejected");
  eq(call({ call_type: "Rejected" }), ["incoming", "rejected"], "call log: rejected");
  eq(call({ call_type: "Missed" }), ["incoming", "missed"], "call log: missed");
  eq(call({ outcome: "missed" }), ["unknown", "missed"], "outcome alone names no direction");
  eq(call({ outgoing: false, answered: false }), ["incoming", "missed"], "flags");
  eq(call({ outgoing: true, answered: false }), ["outgoing", null], "outgoing, flag answered");
  eq(call({ direction: "Incoming", call_state: "ended" }), ["incoming", null], "answered");
  eq(call({ call_type: 3 }), ["unknown", null], "a number is not read");
}

// ---------------------------------------------------------------- encoding of a text file
{
  const read = (b: number[], cut = false) => {
    const r = decodeText(new Uint8Array(b), cut);
    return [r.text, r.encoding, r.guessed];
  };
  eq(read([0xff, 0xfe, 0x47, 0, 0xfc, 0]), ["Gü", "UTF-16 LE", false], "UTF-16 LE");
  eq(read([0xfe, 0xff, 0, 0x47, 0, 0xfc]), ["Gü", "UTF-16 BE", false], "UTF-16 BE");
  eq(read([0xef, 0xbb, 0xbf, 0x47]), ["G", "UTF-8", false], "UTF-8 with BOM");
  eq(read([0x47, 0xc3, 0xbc]), ["Gü", "UTF-8", false], "UTF-8");
  eq(read([0x47, 0xfc, 0x72]), ["Gür", "Windows-1252", true], "not valid UTF-8");
  // Cut in the middle of a character: still UTF-8; at the end of the file it is not.
  eq(read([0x47, 0xc3], true), ["G", "UTF-8", false], "cut character");
  eq(read([0x47, 0xc3])[1], "Windows-1252", "incomplete character at the end of the file");
}

// ---------------------------------------------------------------- blur media: images in a DOCX (ADR 0015)
{
  const page = buildDocxSrcDoc('<section>Text &lt;/head> <img src="data:image/png;base64,AA=="></section>');
  const blurred = blurDocxImages(page);
  const style = blurred.slice(blurred.lastIndexOf("<style>", blurred.indexOf("</head>")), blurred.indexOf("</head>"));
  eq(/^<style>img,svg image\{filter:blur\(/.test(style), true, "blur is in the head");
  eq(blurred.replace(style, ""), page, "nothing else of the document changes");
  eq(/filter/.test(page), false, "not blurred without the setting");
}

// ---------------------------------------------------------------- time filter
{
  // "Open in data" sets the range of one record as it is, also before 1970.
  eq(rawRange("@1700000000000..1700000000001"), "@1700000000000..1700000000001", "range of one record");
  eq(rawRange("@-5..-4"), "@-5..-4", "range before 1970");
  eq(rawRange("@NaN..5"), null, "no number");
  eq(rawRange("nonsense"), null, "text");
}

// ---------------------------------------------------------------- stays near a place (ADR 0022)
{
  const MIN = 60_000;
  const place = { lat: 47, lon: 8, radius: 100 };
  let id = 0;
  const at = (min: number | null, lat = 47, descriptionId = "d") => ({ id: ++id, lat, lon: 8, time: min === null ? null : min * MIN, label: null, descriptionId });
  const brief = (r: { stays: Array<{ from: number; to: number; count: number }>; singles: Array<{ from: number; count: number }> }) => [r.stays.map((v) => [v.from / MIN, v.to / MIN, v.count]), r.singles.map((v) => [v.from / MIN, v.count])];
  eq(brief(nearPlace([at(0), at(30), at(90), at(151), at(160)], place, 60)), [[[0, 90, 3], [151, 160, 2]], []], "a gap over the limit ends a stay, one of exactly the limit does not");
  eq(brief(nearPlace([at(0), at(10), at(200_000), at(200_010)], place, 60)), [[[0, 10, 2], [200_000, 200_010, 2]], []], "months apart: two stays");
  eq(brief(nearPlace([at(0), at(200), at(400)], place, 60)), [[], [[0, 1], [200, 1], [400, 1]]], "sparse recording: single positions");
  eq(brief(nearPlace([at(0), at(200), at(400)], place, 200)), [[[0, 400, 3]], []], "sparse recording with a larger limit: one stay");
  eq(brief(nearPlace([at(0), at(5), at(6, 48), at(7), at(8, 48), at(9), at(9)], place, 60)), [[[0, 5, 2]], [[7, 1], [9, 2]]], "a point outside ends a stay; no duration is no stay");
  const device = [at(0), at(5), at(null), at(3, 48)];
  const points = [...device, at(1, 47, "searches"), at(null, 47, "searches"), at(2, 48, "searches")];
  const o = otherNearPlace(points, device, place);
  eq([o.other.map((h) => [h.descriptionId, h.count]), o.untimed.map((h) => [h.descriptionId, h.count])], [[["searches", 2]], [["d", 1]]], "other hits and hits without time are separate");
}

console.log(failed ? `${failed} failed` : "ok");
process.exit(failed ? 1 : 0);
