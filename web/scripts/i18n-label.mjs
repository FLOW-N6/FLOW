// Finds how an English UI label reads in another language, so help texts name controls exactly as
// the UI shows them. Usage: node scripts/i18n-label.mjs <code> "<English label>" ["<more labels>" …]
import { pathToFileURL } from "node:url";
import { source, table } from "./i18n-todo.mjs";

const [code, ...labels] = process.argv.slice(2);
const src = await source();
const bundled = new Map();
if (["de", "fr", "it", "es"].includes(code)) {
  const { readdirSync } = await import("node:fs");
  const dir = new URL("../src/i18n/dict/", import.meta.url);
  for (const f of readdirSync(dir).filter((n) => n.endsWith(".ts") && n !== "index.ts")) {
    const mod = await import(new URL(f, dir).href);
    for (const part of Object.values(mod)) for (const [k, v] of Object.entries(part)) bundled.set(k, v[code]);
  }
}
const json = bundled.size || code === "en" ? {} : table(code);
for (const label of labels) {
  const hits = [...src].filter(([k]) => k.toLowerCase() === label.toLowerCase());
  if (!hits.length) console.log(`${label} → (not a UI label)`);
  for (const [key] of hits) console.log(`${label} → ${code === "en" ? key : (bundled.get(key) ?? json[key] ?? "(missing)")}`);
}
