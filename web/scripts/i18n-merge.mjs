// Merges translated chunks into web/public/i18n/<code>.json (or web/public/help/<code>.json with
// --help). A chunk is `{ "<key>": "<translation>" }`. Entries with wrong placeholders or unknown keys
// are rejected and listed; the file stays sorted by key so diffs stay small.
// Usage: node scripts/i18n-merge.mjs [--help] <code> <chunk.json> [more chunks …]
import { existsSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { source } from "./i18n-todo.mjs";

const args = process.argv.slice(2);
const help = args[0] === "--help";
if (help) args.shift();
const [code, ...chunks] = args;
if (!code || !chunks.length) {
  console.error("usage: i18n-merge.mjs [--help] <code> <chunk.json> …");
  process.exit(2);
}
const web = fileURLToPath(new URL("../", import.meta.url));
const target = join(web, help ? "public/help" : "public/i18n", `${code}.json`);
const dictKeys = await source();
// English help is the source: tips must name an existing UI text, articles a topic of src/help/index.ts.
const topics = [...readFileSync(join(web, "src/help/index.ts"), "utf8").matchAll(/\{ id: "([\w.]+)"/g)].map((m) => `doc:${m[1]}`);
const known = !help
  ? Object.fromEntries(dictKeys)
  : code === "en"
    ? Object.fromEntries([...[...dictKeys.keys()].map((k) => [`tip:${k}`, 1]), ...topics.map((k) => [k, 1])])
    : JSON.parse(readFileSync(join(web, "public/help/en.json"), "utf8"));
// Placeholder names; a plural block `{n, plural, one {…} other {…}}` counts as `{n}`.
const holes = (s) =>
  [...new Set([...String(s).replace(/\b(=\d+|zero|one|two|few|many|other)\s*\{/g, "").matchAll(/\{(\w+)(?:\}|, plural,)/g)].map((m) => m[1]))].sort().join(",");
const table = existsSync(target) ? JSON.parse(readFileSync(target, "utf8")) : {};
let added = 0;
const rejected = [];
for (const c of chunks) {
  const data = JSON.parse(readFileSync(c, "utf8"));
  for (const [k, v] of Object.entries(data)) {
    if (!(k in known)) rejected.push(`unknown key: ${k}`);
    else if (typeof v !== "string" || !v.trim()) rejected.push(`empty: ${k}`);
    else if (!help && holes(v) !== holes(k)) rejected.push(`placeholders: ${k} → ${v}`);
    else if (!help && (/^\s/.test(k) !== /^\s/.test(v) || /\s$/.test(k) !== /\s$/.test(v))) rejected.push(`leading/trailing space must match the key: ${JSON.stringify(k)} → ${JSON.stringify(v)}`);
    else {
      table[k] = v;
      added++;
    }
  }
}
const sorted = Object.fromEntries(Object.keys(table).sort().map((k) => [k, table[k]]));
writeFileSync(target, JSON.stringify(sorted, null, 1) + "\n");
for (const r of rejected) console.error(r);
console.log(`${code}${help ? " (help)" : ""}: ${added} merged, ${rejected.length} rejected, ${Object.keys(sorted).length} total`);
process.exit(rejected.length ? 1 : 0);
