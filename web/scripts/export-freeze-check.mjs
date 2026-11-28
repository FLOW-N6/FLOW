// The HTML export is a frozen read-only core (ADR 0081): it does not follow every new server query.
// This check makes the freeze explicit instead of letting the two adapters drift silently:
//  1. every query key the server reads is either understood by the sql.js adapter, endpoint-specific,
//     or listed in SERVER_ONLY_QUERY_KEYS (then the export refuses it instead of returning unfiltered rows);
//  2. every required method of DataAdapter is in EXPORT_CORE_METHODS; a new server feature is an
//     optional method (`name?(`), which the sql.js adapter simply does not have.
// Usage: npm run check (runs after adapter-check.ts).
import { readdirSync, readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const WEB = join(dirname(fileURLToPath(import.meta.url)), "..");
// The server reads query keys in the viewer and in the query layer (crate flown6-query).
const SERVER_SRC = ["flown6-view", "flown6-query"].map((c) => join(WEB, "..", "crates", c, "src"));
const read = (p) => readFileSync(p, "utf8");
const rustFiles = (dir) =>
  readdirSync(dir, { withFileTypes: true }).flatMap((e) => (e.isDirectory() ? rustFiles(join(dir, e.name)) : e.name.endsWith(".rs") ? [join(dir, e.name)] : []));

const sqlTs = read(join(WEB, "src/adapter/sql.ts"));
const sqljsTs = read(join(WEB, "src/adapter/sqljs.ts"));
const typesTs = read(join(WEB, "src/adapter/types.ts"));

/** Constant string array `export const NAME = [ ... ]` from sql.ts. */
function constList(name) {
  const m = sqlTs.match(new RegExp(`export const ${name}[^=]*=\\s*\\[([^\\]]*)\\]`));
  if (!m) throw new Error(`${name} missing in src/adapter/sql.ts`);
  return new Set([...m[1].matchAll(/"([^"]+)"/g)].map((x) => x[1]));
}

const keysOf = (text, patterns) => new Set(patterns.flatMap((re) => [...text.matchAll(re)].map((m) => m[1])));
// Query parameters of the viewer (query::Params); `query.rs` reads them with `get(p, "…")`.
const server = keysOf(SERVER_SRC.flatMap(rustFiles).map(read).join("\n"), [/\bget\(p, "([A-Za-z_]+)"\)/g, /\bp\s*\.get\("([A-Za-z_]+)"\)/g]);
const exported = keysOf(sqlTs + sqljsTs, [/\b(?:get|\w*[pP]aram)\(p, "([A-Za-z_]+)"/g, /\bp\s*\.([A-Za-z_]+)\b(?!\()/g, /\bp\["([A-Za-z_]+)"\]/g, /\bp\s*\.get\("([A-Za-z_]+)"\)/g]);
const serverOnly = constList("SERVER_ONLY_QUERY_KEYS");
const endpoint = constList("ENDPOINT_QUERY_KEYS");
const core = constList("EXPORT_CORE_METHODS");

let failed = 0;
const fail = (m) => {
  failed++;
  console.error("FAIL", m);
};

for (const k of [...server].sort()) {
  if (exported.has(k) || serverOnly.has(k) || endpoint.has(k)) continue;
  fail(`query key "${k}" is read by the server but neither by the HTML export nor listed: implement it in src/adapter/sql.ts (core) or add it to SERVER_ONLY_QUERY_KEYS (the export then refuses it)`);
}
for (const k of serverOnly) {
  if (exported.has(k)) fail(`"${k}" is in SERVER_ONLY_QUERY_KEYS but the HTML export reads it: remove it from the list`);
  if (!server.has(k)) fail(`"${k}" is in SERVER_ONLY_QUERY_KEYS but the server no longer reads it: remove it from the list`);
}

const body = typesTs.match(/export interface DataAdapter \{([\s\S]*?)\n\}/)?.[1];
if (!body) throw new Error("interface DataAdapter not found in src/adapter/types.ts");
const required = new Set([...body.matchAll(/^  ([A-Za-z]+)\(/gm)].map((m) => m[1]));
for (const m of [...required].sort()) {
  if (!core.has(m)) fail(`DataAdapter.${m} is required but not in EXPORT_CORE_METHODS: make it optional (\`${m}?(\`) – the HTML export is frozen – or add it to the core deliberately`);
}
for (const m of core) if (!required.has(m)) fail(`EXPORT_CORE_METHODS lists "${m}", which is not a required DataAdapter method`);

console.log(`export freeze: ${server.size} server query keys, ${serverOnly.size} server-only, ${required.size} core methods`);
if (failed) process.exit(1);
console.log("ok");
