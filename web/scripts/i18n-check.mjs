// Checks the dictionaries (src/i18n/dict/*.ts) against the t()/tn() calls in the code:
// missing and unused entries, mismatched placeholders, non-literal keys.
// Usage: npm run i18n   (exit 1 on errors)
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { checkServer, rustStrings } from "./i18n-server.mjs";

const root = fileURLToPath(new URL("../src/", import.meta.url));
const dictDir = join(root, "i18n/dict");

const files = (dir) =>
  readdirSync(dir).flatMap((n) => {
    const p = join(dir, n);
    return statSync(p).isDirectory() ? files(p) : /\.tsx?$/.test(n) ? [p] : [];
  });

const dict = new Map();
const errors = [];
for (const f of readdirSync(dictDir).filter((n) => n.endsWith(".ts") && n !== "index.ts")) {
  const mod = await import(pathToFileURL(join(dictDir, f)).href);
  // Parts named `backend` translate texts the server delivers (e.g. categories): count as used.
  for (const [name, part] of Object.entries(mod)) {
    for (const [k, v] of Object.entries(part)) {
      if (dict.has(k)) errors.push(`duplicate (${f}, ${dict.get(k).file}): ${k}`);
      // `server.ts` translates server texts via `ts()` (src/i18n/server.ts); checked against the Rust code further below.
      dict.set(k, { ...v, file: f, part: name, backend: name === "backend" || f === "server.ts" });
    }
  }
}

const unquote = (lit) => JSON.parse(lit[0] === "'" ? `"${lit.slice(1, -1).replace(/"/g, '\\"')}"` : lit);
const STR = String.raw`("(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*')`;
const used = new Map();
for (const f of files(root).filter((f) => !f.startsWith(dictDir))) {
  const src = readFileSync(f, "utf8");
  const rel = relative(root, f);
  for (const m of src.matchAll(new RegExp(String.raw`\bt\(\s*` + STR, "g"))) used.set(unquote(m[1]), rel);
  for (const m of src.matchAll(new RegExp(String.raw`\btn\([^,]+,\s*` + STR + String.raw`\s*,\s*` + STR, "g"))) {
    used.set(unquote(m[1]), rel);
    used.set(unquote(m[2]), rel);
  }
  for (const m of src.matchAll(/\bt\(\s*`/g)) errors.push(`${rel}: t() with template literal (position ${m.index})`);
}

for (const [k, e] of dict) if (e.backend && !used.has(k)) used.set(k, e.file);
// Placeholder names; a plural block `{n, plural, one {…} other {…}}` counts as `{n}`.
const holes = (s) =>
  [...new Set([...String(s).replace(/\b(=\d+|zero|one|two|few|many|other)\s*\{/g, "").matchAll(/\{(\w+)(?:\}|, plural,)/g)].map((m) => m[1]))].sort().join(",");
for (const [k, file] of used) {
  const e = dict.get(k);
  if (!e) {
    errors.push(`missing (${file}): ${k}`);
    continue;
  }
  for (const l of ["de", "fr", "it", "es"]) {
    if (typeof e[l] !== "string" || !e[l]) errors.push(`${l} missing (${e.file}): ${k}`);
    else if (holes(e[l]) !== holes(k)) errors.push(`placeholders ${l} (${e.file}): ${k} → ${e[l]}`);
  }
}
// JSON languages (web/public/i18n/<code>.json): placeholders must match; missing texts fall back to
// English and are only reported (fill them with scripts/i18n-todo.mjs).
const jsonDir = join(root, "../public/i18n");
const coverage = [];
for (const f of existsSync(jsonDir) ? readdirSync(jsonDir).filter((n) => n.endsWith(".json")) : []) {
  const code = f.replace(/\.json$/, "");
  let table;
  try {
    table = JSON.parse(readFileSync(join(jsonDir, f), "utf8"));
  } catch (e) {
    errors.push(`${f}: invalid JSON (${e.message})`);
    continue;
  }
  let missing = 0;
  const absent = [];
  for (const k of dict.keys()) {
    const v = table[k];
    if (typeof v !== "string" || !v) {
      missing++;
      absent.push(k);
    } else if (holes(v) !== holes(k)) errors.push(`placeholders ${code}: ${k} → ${v}`);
  }
  // Named, so a gap is seen (and filled with scripts/i18n-todo.mjs) instead of only counted.
  if (absent.length) console.warn(`${code}: ${absent.length} texts missing (English shown): ${absent.slice(0, 8).map((k) => JSON.stringify(k)).join(", ")}${absent.length > 8 ? " …" : ""}`);
  const stale = Object.keys(table).filter((k) => !dict.has(k)).length;
  coverage.push(`${code} ${dict.size - missing}/${dict.size}${stale ? ` (${stale} stale)` : ""}`);
}
// Help texts (web/public/help/<code>.json, en.json is the source): tips must name a UI text, links
// must point to a topic, and articles keep the structure of the English one.
const helpDir = join(root, "../public/help");
const helpEn = existsSync(join(helpDir, "en.json")) ? JSON.parse(readFileSync(join(helpDir, "en.json"), "utf8")) : {};
const topics = new Set([...readFileSync(join(root, "help/index.ts"), "utf8").matchAll(/\{ id: "([\w.]+)"/g)].map((m) => m[1]));
const shape = (md) => [(md.match(/^#{1,4} /gm) ?? []).length, (md.match(/\]\(help:/g) ?? []).length, (md.match(/^\|/gm) ?? []).length].join("/");
const helpCoverage = [];
for (const f of existsSync(helpDir) ? readdirSync(helpDir).filter((n) => n.endsWith(".json")) : []) {
  const code = f.replace(/\.json$/, "");
  const table = JSON.parse(readFileSync(join(helpDir, f), "utf8"));
  let missing = 0;
  for (const [k, en] of Object.entries(helpEn)) {
    const v = table[k];
    if (!v) {
      missing++;
      // de/fr/it/es are maintained by hand together with the code: a missing tip or article
      // there is an error, the other languages are filled in rounds (scripts/i18n-todo.mjs --help).
      if (["de", "fr", "it", "es"].includes(code)) errors.push(`help ${code}: missing ${k}`);
      else console.warn(`help ${code}: missing ${k}`);
      continue;
    }
    if (k.startsWith("tip:") && !dict.has(k.slice(4))) errors.push(`help ${code}: tip for unknown UI text: ${k}`);
    for (const m of v.matchAll(/\]\(help:([\w.]+)\)/g)) if (!topics.has(m[1])) errors.push(`help ${code}: link to unknown topic ${m[1]} in ${k}`);
    if (k.startsWith("doc:") && shape(v) !== shape(en)) console.warn(`help ${code}: structure differs from English in ${k} (${shape(v)} vs ${shape(en)})`);
  }
  // A key the English source no longer has (renamed UI text, e.g. "Colour mode" → "Color mode") is
  // never shown: the tip then falls back to English although a translation exists.
  if (code !== "en") for (const k of Object.keys(table)) if (!(k in helpEn)) errors.push(`help ${code}: key not in en.json (renamed or removed?): ${k}`);
  if (code !== "en") helpCoverage.push(`${code} ${Object.keys(helpEn).length - missing}/${Object.keys(helpEn).length}`);
}
for (const t of topics) if (!helpEn[`doc:${t}`]) console.warn(`help: no article for topic ${t}`);
// Server texts: every message from crates/flown6-view is translated or excluded with a reason.
const srv = checkServer(dict);
errors.push(...srv.errors);
// Activity log: every action the Rust code writes (`.log(author, "<action>", …)` or an
// `INSERT INTO activity` with a literal action) has a label in ACTION of ReportsView.tsx;
// otherwise the log shows the raw key.
{
  const reports = readFileSync(join(root, "views/ReportsView.tsx"), "utf8");
  const block = reports.match(/const ACTION\b[^{]*\{\n([\s\S]*?)\n\};/)?.[1] ?? "";
  const labelled = new Set([...block.matchAll(/^\s*"([a-z_.]+)":/gm)].map((m) => m[1]));
  if (!labelled.size) errors.push("activity actions: ACTION map not found in views/ReportsView.tsx");
  const cratesDir = fileURLToPath(new URL("../../crates/", import.meta.url));
  const rust = (dir) =>
    readdirSync(dir).flatMap((n) => {
      const p = join(dir, n);
      if (statSync(p).isDirectory()) return n === "tests" || n === "target" ? [] : rust(p);
      return n.endsWith(".rs") ? [p] : [];
    });
  const logged = new Map();
  for (const f of rust(cratesDir)) {
    for (const s of rustStrings(f)) {
      if (/^[a-z]+(\.[a-z_]+)+$/.test(s.text) && /\.log\(\s*[^,;]*,\s*$/.test(s.ctx)) logged.set(s.text, relative(cratesDir, f));
      if (/INSERT INTO activity/.test(s.text)) for (const m of s.text.matchAll(/'([a-z]+(?:\.[a-z_]+)+)'/g)) logged.set(m[1], relative(cratesDir, f));
    }
  }
  for (const [a, f] of logged) if (!labelled.has(a)) errors.push(`activity action without a label in ReportsView.tsx ACTION (${f}): ${a}`);
}
for (const w of srv.warnings) console.warn(w);
const unused = [...dict.keys()].filter((k) => !used.has(k));
for (const k of unused) console.warn(`unused (${dict.get(k).file}): ${k}`);
for (const e of errors) console.error(e);
console.log(`${used.size} texts, ${dict.size} entries, ${errors.length} errors, ${unused.length} unused`);
if (helpCoverage.length) console.log(`Help: ${helpCoverage.join(", ")}`);
if (coverage.length) console.log(`JSON languages: ${coverage.join(", ")}`);
if (srv.stats) console.log(`Server texts (flown6-view, acquisition device listing): ${srv.stats.found} found, ${srv.stats.translated} translated, ${srv.stats.ignored} excluded, ${srv.stats.missing} open; ${srv.stats.deep} patterns for deeper crates`);
process.exit(errors.length ? 1 : 0);
