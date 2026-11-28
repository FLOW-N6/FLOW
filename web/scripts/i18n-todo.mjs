// Lists the texts a JSON language (web/public/i18n/<code>.json) still lacks, with the English source
// and the dictionary area as context; input for translating.
// Usage: node scripts/i18n-todo.mjs [--help] <code> [out.json]
import { existsSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const web = fileURLToPath(new URL("../", import.meta.url));
const dictDir = join(web, "src/i18n/dict");

export async function source() {
  const out = new Map();
  for (const f of readdirSync(dictDir).filter((n) => n.endsWith(".ts") && n !== "index.ts")) {
    const mod = await import(pathToFileURL(join(dictDir, f)).href);
    for (const part of Object.values(mod)) for (const [k, v] of Object.entries(part)) out.set(k, { en: k, area: f.replace(/\.ts$/, "") });
  }
  return out;
}

export function table(code) {
  const p = join(web, "public/i18n", `${code}.json`);
  return existsSync(p) ? JSON.parse(readFileSync(p, "utf8")) : {};
}

if (import.meta.url === pathToFileURL(process.argv[1]).href) {
  const args = process.argv.slice(2);
  // --help: texts of the help layer (public/help/en.json is the source).
  const help = args[0] === "--help";
  if (help) args.shift();
  const [code, file] = args;
  if (!code) {
    console.error("usage: i18n-todo.mjs <code> [out.json]");
    process.exit(2);
  }
  const src = help
    ? new Map(Object.entries(JSON.parse(readFileSync(join(web, "public/help/en.json"), "utf8"))).map(([k, v]) => [k, { en: v }]))
    : await source();
  const have = help ? (existsSync(join(web, "public/help", `${code}.json`)) ? JSON.parse(readFileSync(join(web, "public/help", `${code}.json`), "utf8")) : {}) : table(code);
  const todo = {};
  for (const [k, v] of src) if (!have[k]) todo[k] = v;
  // One entry per line, so the file can be read and translated in slices.
  const json = "{\n" + Object.entries(todo).map(([k, v]) => ` ${JSON.stringify(k)}: ${JSON.stringify(v)}`).join(",\n") + "\n}\n";
  if (file) writeFileSync(file, json);
  else console.log(json);
  console.error(`${code}: ${Object.keys(todo).length} of ${src.size} missing`);
}
