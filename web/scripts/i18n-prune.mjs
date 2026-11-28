// Removes stale entries (keys no longer in the dictionaries) from every web/public/i18n/<code>.json.
// Usage: node scripts/i18n-prune.mjs
import { readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { source } from "./i18n-todo.mjs";

const dir = fileURLToPath(new URL("../public/i18n/", import.meta.url));
const keys = await source();
for (const f of readdirSync(dir).filter((n) => n.endsWith(".json"))) {
  const table = JSON.parse(readFileSync(join(dir, f), "utf8"));
  const kept = Object.fromEntries(Object.entries(table).filter(([k]) => keys.has(k)));
  const removed = Object.keys(table).length - Object.keys(kept).length;
  if (removed) writeFileSync(join(dir, f), JSON.stringify(kept, null, 1) + "\n");
  console.log(`${f}: ${removed} stale removed`);
}
