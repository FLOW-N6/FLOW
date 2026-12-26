// Compares the two data adapters: HTTP (`flowN6 view`) against sql.js (HTML export) on
// the same case file. Both must return the same JSON for the same requests.
//
//   cargo run -p flown6-view --example demo-case -- /tmp/demo/case.db --lists --export /tmp/demo/html --serve --no-open --port 7791
//   node scripts/compare.mjs 'http://127.0.0.1:7791/?t=<token>' /tmp/demo/html/index.html
// (the address the viewer printed, with its access token, ADR 0086)
//
// Needs playwright-core (devDependency) and a Chrome/Chromium (CHROME=…, else found by browser.mjs).
import { chromium } from "playwright-core";
import { findChrome } from "./browser.mjs";
import { pathToFileURL } from "node:url";
import { resolve } from "node:path";
import { isDeepStrictEqual } from "node:util";

const [server = "http://127.0.0.1:7791/", exportIndex] = process.argv.slice(2);
if (!exportIndex) {
  console.error("Usage: node scripts/compare.mjs <server-url> <export/index.html>");
  process.exit(1);
}

const T0 = 1_772_352_000_000;
const CHAT = "android/org.example.chat/messages";
const CHAT_DIR = "data/data/org.example.chat/databases";
const MAPS_DIR = "data/data/org.example.maps/files";
const queries = [
  ["tree", {}],
  ["tree", { q: "Nordtor" }],
  ["artifacts", {}],
  ["artifacts", { group: "communication", limit: 7, offset: 3 }],
  ["artifacts", { q: "nord" }],
  ["artifacts", { q: "quill@example.org" }],
  ["artifacts", { description: "android/org.example.browser/history", sort: "d.visit_count.desc" }],
  ["artifacts", { description: CHAT, "f.d.chat": "Bergtour", sort: "d.sender.asc" }],
  ["artifacts", { description: "android/org.example.maps/visits", "f.d.departed": `@${T0}..${T0 + 86_400_000}` }],
  ["artifacts", { "f.ts": `@${T0}..${T0 + 86_400_000}`, sort: "path.asc" }],
  ["artifacts", { from: T0, to: T0 + 7_200_000 }],
  ["artifacts", { errors: "only" }],
  ["artifacts", { deleted: "only" }],
  ["artifacts", { deleted: "exclude", description: "android/org.example.browser/history" }],
  ["artifacts", { dedupe: "1" }],
  ["artifacts", { dedupe: "1", deleted: "only" }],
  ["tree", { dedupe: "1" }],
  ["tree", { deleted: "only" }],
  // Filter "Carving" (ADR 0028): the server computes via ID ranges, sql.js via `source_ref`.
  ["artifacts", { carved: "only" }],
  ["artifacts", { carved: "exclude", sort: "path.asc", limit: 30 }],
  ["artifacts", { carved: "nofragments", deleted: "only" }],
  ["artifacts", { carved: "exclude", q: "nord" }],
  ["tree", { carved: "only" }],
  ["tree", { carved: "exclude" }],
  ["tree", { carved: "nofragments" }],
  ["histogram", { carved: "exclude", buckets: 12 }],
  ["events", { carved: "exclude", limit: 20 }],
  ["events", { carved: "only" }],
  ["lanes", { carved: "nofragments", buckets: 24 }],
  ["artifacts", { "f.description": "verlauf", limit: 3 }],
  ["artifacts", { "f.summary": "Seil" }],
  ["artifacts", { category: "media", hasMedia: 1 }],
  ["artifacts", { kind: "images" }],
  ["artifacts", { kind: "images,video,audio,media-other" }],
  ["artifacts", { kind: "word,excel,powerpoint,writer,calc,impress,pdf,text,documents-other,notes", sort: "ts.asc" }],
  ["artifacts", { kind: "unbekannt" }],
  ["tree", { kind: "images" }],
  ["histogram", { kind: "images" }],
  ["artifacts", { tagMode: "none", limit: 5 }],
  ["histogram", { buckets: 12 }],
  ["histogram", { group: "locations" }],
  ["threads", {}],
  ["threads", { q: "Proviant" }],
  ["threads", { "f.participants": "Orla", sort: "messageCount.desc" }],
  ["threads", { "f.lastActivity": `@${T0}..${T0 + 86_400_000 * 3}`, sort: "title.asc" }],
  ["artifacts", { sort: "description.asc", limit: 40 }],
  ["artifacts", { sort: "d.sender.desc", description: CHAT }],
  ["events", { sort: "field.asc", limit: 40 }],
  ["events", { "f.field": "Ankunft" }],
  ["threads", { sort: "participants.asc" }],
  ["threads", { sort: "path.desc" }],
  ["threads", { "f.path": "chat" }],
  ["threads", { "f.participants": "Quill" }],
  ["thread", `${CHAT}|Bergtour Planung`],
  // Several arguments as an array: pages of the history (newest first) and the attachments.
  ["messages", [`${CHAT}|Zephyrine Moss`, {}]],
  ["messages", [`${CHAT}|Bergtour Planung`, { limit: 4, offset: 3 }]],
  ["attachments", [`${CHAT}|Bergtour Planung`, {}]],
  ["attachments", [`${CHAT}|Zephyrine Moss`, { limit: 2 }]],
  ["locations", { group: "locations" }],
  ["locations", { group: "locations", q: "Nordtor" }],
  ["events", {}],
  ["events", { limit: 20, offset: 40, sort: "ts.asc" }],
  ["events", { from: T0, to: T0 + 86_400_000, "f.field": "departed" }],
  ["lanes", { buckets: 30 }],
  ["lanes", { from: T0, to: T0 + 86_400_000, buckets: 24 }],
  ["timeline", { bucket: "hour" }],
  ["timeline", { bucket: "day", from: T0, to: T0 + 86_400_000 * 2 }],
  ["artifact", 1],
  ["artifact", 60],
  ["tags", undefined],
  // Paths via the derived structures (schema 5, ADR 0013) and their counterparts
  ["artifacts", { sort: "ts.asc", limit: 30, offset: 70 }],
  ["artifacts", { sort: "path.asc", limit: 25, offset: 10 }],
  ["artifacts", { sort: "description.desc", limit: 25, offset: 50 }],
  ["artifacts", { group: "communication", sort: "path.desc" }],
  ["artifacts", { limit: 9, offset: 30, includeTotal: 0 }],
  ["artifacts", { thread: `${CHAT}|Bergtour Planung`, sort: "ts.asc" }],
  ["artifacts", { timed: 1, category: "location" }],
  ["artifacts", { tagMode: "any" }],
  ["tree", { from: T0, to: T0 + 86_400_000 }],
  ["histogram", { description: CHAT, buckets: 9 }],
  ["histogram", { q: "nord" }],
  ["threads", { limit: 1, offset: 1, includeTotal: 0 }],
  ["events", { group: "locations", sort: "field.desc", limit: 15 }],
  ["events", { description: CHAT, sort: "ts.asc", limit: 7, offset: 5 }],
  ["events", { "f.ts": `@${T0}..${T0 + 86_400_000}`, sort: "path.asc" }],
  ["events", { q: "nord", limit: 10, includeTotal: 0 }],
  ["lanes", { group: "communication", buckets: 17 }],
  ["lanes", { "f.path": "chat", buckets: 12 }],
  ["timeline", { bucket: "hour", description: CHAT, "f.field": "zeit" }],
  ["locations", { from: T0, to: T0 + 86_400_000 }],
  // List matching (ADR 0019): hits from the export, without entries (`--lists`).
  ["lists", undefined],
  ["listMatches", [1]],
  ["listMatches", [3, 1]],
  ["artifacts", { alerts: "only" }],
  ["artifacts", { lists: "1,3", sort: "ts.asc" }],
  ["artifacts", { lists: "3", listMode: "without", limit: 20 }],
  ["artifacts", { known: "exclude", limit: 5 }],
  ["artifacts", { category: "media", hasMedia: 1, sort: "ts.asc" }],
  ["tree", {}],
  ["tree", { alerts: "only" }],
  ["threads", { alerts: "only" }],
  // Relations and file system (from the case file's paths)
  // Relations (ADR 0030): views, levels, time range, evidence
  ["relations", [{}, {}]],
  ["relations", [{}, { mode: "top", level: "identifier", limit: 25 }]],
  ["relations", [{ q: "Bergtour" }, { mode: "top" }]],
  ["relations", [{ group: "communication", from: T0, to: T0 + 86_400_000 * 2 }, { mode: "focus" }]],
  ["relations", [{ group: "locations" }, { mode: "top", limit: 200 }]],
  ["relations", [{}, { mode: "top", from: T0, to: T0 + 86_400_000 }]],
  ["relations", [{}, { mode: "neighbors", ids: ["person:nutzer"], limit: 3, offset: 1, have: ["geraet"] }]],
  ["relations", [{}, { mode: "path", ids: ["geraet", "name:org.example.chat:zephyrine moss"] }]],
  ["relations", [{}, { mode: "common", ids: ["geraet", "name:org.example.chat:zephyrine moss"] }]],
  ["relations", [{}, { mode: "search", q: "Moss" }]],
  ["relations", [{}, { mode: "nodes", ids: ["person:nutzer", "gibt-es-nicht"] }]],
  ["relationEvidence", [{}, { ids: ["person:nutzer", "name:org.example.chat:zephyrine moss"], limit: 5, offset: 2 }]],
  ["relationEvidence", [{}, { ids: ["geraet", "person:nutzer"] }]],
  ["relationCuration", undefined],
  ["files", [""]],
  ["files", ["", "chat"]],
  ["files", ["data"]],
  // Folder filter (ADR 0069): the server goes via ID ranges of the records, sql.js via the source file IDs.
  ["artifacts", { folders: JSON.stringify([CHAT_DIR]) }],
  ["artifacts", { folders: JSON.stringify([CHAT_DIR, MAPS_DIR]), sort: "ts.asc" }],
  ["artifacts", { folders: JSON.stringify(["data/data"]), foldersRecursive: "0" }],
  ["artifacts", { folders: JSON.stringify([CHAT_DIR]), foldersMode: "exclude", limit: 30 }],
  ["artifacts", { folders: JSON.stringify(["data"]), deleted: "only" }],
  ["artifacts", { folders: JSON.stringify(["gibt/es/nicht"]) }],
  ["artifacts", { folders: JSON.stringify([""]), foldersMode: "exclude" }],
  ["tree", { folders: JSON.stringify([CHAT_DIR]) }],
  ["histogram", { folders: JSON.stringify([MAPS_DIR]), buckets: 12 }],
  ["events", { folders: JSON.stringify([CHAT_DIR]), limit: 20 }],
  ["lanes", { folders: JSON.stringify([CHAT_DIR]), foldersMode: "exclude", buckets: 24 }],
  ["threads", { folders: JSON.stringify([CHAT_DIR]) }],
  ["threads", { folders: JSON.stringify([MAPS_DIR]) }],
  ["locations", { group: "locations", folders: JSON.stringify([MAPS_DIR]) }],
  ["folderCounts", ["", {}]],
  ["folderCounts", ["data/data", { deleted: "only" }]],
  ["folderCounts", ["data/data", { q: "nord" }]]
];

// Intended differences: availability (store vs. export folder), raw data (image).
function normalize(v) {
  if (Array.isArray(v)) return v.map(normalize);
  if (v && typeof v === "object") {
    const o = {};
    for (const [k, x] of Object.entries(v)) {
      if (k === "raw") continue;
      if (k === "available") o[k] = x !== null && x !== false;
      else o[k] = normalize(x);
    }
    return o;
  }
  return v;
}

const browser = await chromium.launch({ executablePath: findChrome(), args: ["--allow-file-access-from-files", "--no-sandbox"] });
const ctx = await browser.newContext();
const pages = {};
for (const [name, url] of [
  ["http", server],
  ["sqljs", pathToFileURL(resolve(exportIndex)).href]
]) {
  const page = await ctx.newPage();
  page.on("pageerror", (e) => console.error(`[${name}] ${e.message}`));
  await page.goto(url);
  await page.waitForSelector(".rail__artifact-nav", { timeout: 20000 });
  pages[name] = page;
}

// Gallery stacks: key = SHA-256 of a medium from list matching (`--lists`).
const sha = await pages.http.evaluate(() => window.flown6.api.listMatches(1).then((r) => r.matches[0]?.value ?? ""));
queries.push(["stackCounts", [{}, "identical", [sha, "kein-hash"]]], ["stackCounts", [{ group: "communication" }, "normal", [sha]]], ["stackCounts", [{ hasMedia: 1, q: "nord" }, "strict", [sha]]]);

let failed = 0;
for (const [method, arg] of queries) {
  const results = {};
  for (const [name, page] of Object.entries(pages)) {
    results[name] = normalize(await page.evaluate(([m, a]) => (Array.isArray(a) ? window.flown6.api[m](...a) : window.flown6.api[m](a)), [method, arg]));
  }
  const a = JSON.stringify(results.http);
  const b = JSON.stringify(results.sqljs);
  // JSON objects have no meaningful key order; arrays (e.g. sorted
  // records) do. stringify would report identical objects as a difference.
  if (isDeepStrictEqual(results.http, results.sqljs)) console.log(`ok   ${method} ${JSON.stringify(arg)}`);
  else {
    failed += 1;
    let i = 0;
    while (i < a.length && a[i] === b[i]) i += 1;
    const from = Math.max(0, i - 200);
    console.log(`DIFF ${method} ${JSON.stringify(arg)} (from character ${from})\n  http : ${a.slice(from, from + 600)}\n  sqljs: ${b.slice(from, from + 600)}`);
  }
}
await browser.close();
console.log(failed ? `${failed} difference(s)` : "Both adapters return identical results.");
process.exit(failed ? 1 : 0);
