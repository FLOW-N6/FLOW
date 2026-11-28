// Measures the viewer API on a real case (case file or case with exhibits). Unlike
// bench.mjs (synthetic case from gen.py) the script derives the queries from the case: largest
// description, largest chat description, longest conversation, exhibits, deep offsets.
//
//   node tools/perfgen/bench-real.mjs <viewer-url incl. ?t=token> [regex] [--json out.json] [--terms a,b,c]
//
// Three runs per query; shown are the first and the median of the warm runs.
const args = process.argv.slice(2);
// The viewer's access token (ADR 0086): from `?t=` of the printed address or FLOWN6_LOCAL_TOKEN.
const base = args[0] ? new URL(args[0]) : null;
const TOKEN = base?.searchParams.get("t") ?? process.env.FLOWN6_LOCAL_TOKEN ?? null;
const B = base ? base.origin + base.pathname.replace(/\/$/, "") : null;
const AUTH = TOKEN ? { Authorization: `Bearer ${TOKEN}` } : {};
if (!B) {
  console.error("Usage: node tools/perfgen/bench-real.mjs <base-url> [regex] [--json out.json] [--terms a,b]");
  process.exit(1);
}
const opt = (k) => (args.includes(k) ? args[args.indexOf(k) + 1] : null);
const jsonOut = opt("--json");
const only = args[1] && !args[1].startsWith("--") ? new RegExp(args[1]) : null;
const terms = (opt("--terms") ?? "password,bitcoin,zzzqqxx").split(",");
const qs = (o) => (Object.keys(o).length ? "?" + new URLSearchParams(o).toString() : "");
const TIMEOUT = 120_000;

async function get(path, q = {}) {
  const r = await fetch(B + path + qs(q), { headers: AUTH, signal: AbortSignal.timeout(TIMEOUT) });
  if (!r.ok) throw new Error(`${path}: HTTP ${r.status} ${(await r.text()).slice(0, 200)}`);
  return r.json();
}

const t0 = performance.now();
const meta = await get("/api/meta");
const metaMs = performance.now() - t0;
const total = meta.totals.artifacts;
const descs = [...meta.descriptions].sort((a, b) => b.count - a.count);
const big = descs[0];
const chat = descs.find((d) => d.views?.chat);
const timed = descs.find((d) => d.primaryTime && d.count > 1000) ?? big;
const exhibits = meta.fall?.exhibits ?? meta.sources ?? [];
const ex = exhibits.map((e) => e.id ?? e.prefix);
const mid = meta.timeMin && meta.timeMax ? Math.round((meta.timeMin + meta.timeMax) / 2) : null;
let thread = null;
try {
  const t = await get("/api/threads", { sort: "messages.desc", limit: 1 });
  thread = t.rows?.[0]?.key ?? null;
} catch {}
console.log(
  `Case: ${meta.name} — ${total.toLocaleString("en-US")} records, ${meta.descriptions.length} descriptions, ${ex.length} exhibits; meta ${metaMs.toFixed(0)} ms`,
);
console.log(`Largest: ${big.id} (${big.count}); chat: ${chat?.id} (${chat?.count}); conversation: ${thread}`);

const [t1, t2, t3] = terms;
const cases = [
  ["meta", "/api/meta", {}],
  ["Tree", "/api/tree", {}],
  ["Tree full text frequent", "/api/tree", { q: t1 }],
  ["List all, page 1", "/api/artifacts", { limit: 200 }],
  ["List all, offset 50 %", "/api/artifacts", { limit: 200, offset: Math.floor(total / 2) }],
  ["List all, offset 99 %", "/api/artifacts", { limit: 200, offset: Math.floor(total * 0.99) }],
  ["List largest description", "/api/artifacts", { description: big.id, limit: 200 }],
  ["List largest, offset 90 %", "/api/artifacts", { description: big.id, limit: 200, offset: Math.floor(big.count * 0.9) }],
  ["List group communication", "/api/artifacts", { group: "communication", limit: 200 }],
  ["List category media", "/api/artifacts", { category: "media", limit: 200 }],
  ["List with media", "/api/artifacts", { hasMedia: "1", limit: 200 }],
  ["List defaults (dedupe+fileOnce)", "/api/artifacts", { dedupe: 1, fileOnce: 1, limit: 200 }],
  ["List defaults, offset 50 %", "/api/artifacts", { dedupe: 1, fileOnce: 1, limit: 200, offset: Math.floor(total / 4) }],
  ["List ts.asc", "/api/artifacts", { sort: "ts.asc", limit: 200 }],
  ["List ts.desc, offset 50 %", "/api/artifacts", { sort: "ts.desc", limit: 200, offset: Math.floor(total / 2) }],
  ["Sort type", "/api/artifacts", { sort: "description.asc", limit: 200 }],
  ["Sort path", "/api/artifacts", { sort: "path.asc", limit: 200 }],
  ["Sort path, offset 50 %", "/api/artifacts", { sort: "path.desc", limit: 200, offset: Math.floor(total / 2) }],
  ["Period 30 days around middle", "/api/artifacts", mid ? { from: mid - 15 * 86_400_000, to: mid + 15 * 86_400_000, limit: 200 } : null],
  ["Deleted only", "/api/artifacts", { deleted: "only", limit: 200 }],
  ["With errors only", "/api/artifacts", { errors: "only", limit: 200 }],
  ["Without tag", "/api/artifacts", { tagMode: "none", limit: 200 }],
  ["One exhibit", "/api/artifacts", ex.length ? { sources: ex[Math.floor(ex.length / 2)], limit: 200 } : null],
  ["One exhibit, tree", "/api/tree", ex.length ? { sources: ex[Math.floor(ex.length / 2)] } : null],
  ["One exhibit, histogram", "/api/artifacts/histogram", ex.length ? { sources: ex[Math.floor(ex.length / 2)], buckets: 36 } : null],
  ["Two exhibits", "/api/artifacts", ex.length > 1 ? { sources: `${ex[0]},${ex[ex.length - 1]}`, limit: 200 } : null],
  [`Full text “${t1}”`, "/api/artifacts", { q: t1, limit: 200 }],
  [`Full text “${t1}” + defaults`, "/api/artifacts", { q: t1, dedupe: 1, fileOnce: 1, limit: 200 }],
  [`Full text “${t2}”`, "/api/artifacts", { q: t2, limit: 200 }],
  [`Full text “${t3}” (no hit)`, "/api/artifacts", { q: t3, limit: 200 }],
  [`Content filter “${t1}”`, "/api/artifacts", { "f.summary": t1, dedupe: 1, fileOnce: 1, limit: 200 }],
  [`Content filter “${t3}” (no hit)`, "/api/artifacts", { "f.summary": t3, limit: 200 }],
  ["Histogram all", "/api/artifacts/histogram", { buckets: 36 }],
  ["Histogram defaults", "/api/artifacts/histogram", { dedupe: 1, fileOnce: 1, buckets: 36 }],
  [`Histogram full text “${t1}”`, "/api/artifacts/histogram", { q: t1, buckets: 36 }],
  ["Conversations", "/api/threads", { limit: 200 }],
  ["Conversations participants", "/api/threads", { sort: "participants.asc", limit: 200 }],
  [`Conversations full text “${t1}”`, "/api/threads", { q: t1, limit: 200 }],
  ["Thread head (longest)", "/api/thread", thread ? { key: thread } : null],
  ["Thread messages (longest)", "/api/thread/messages", thread ? { key: thread } : null],
  ["Thread attachments (longest)", "/api/thread/attachments", thread ? { key: thread } : null],
  ["Timeline page 1", "/api/timeline/events", { limit: 200 }],
  ["Timeline offset 50 %", "/api/timeline/events", { limit: 200, offset: Math.floor(total / 2) }],
  ["Timeline ts.asc", "/api/timeline/events", { limit: 200, sort: "ts.asc" }],
  ["Timeline sort time field", "/api/timeline/events", { limit: 200, sort: "field.asc" }],
  ["Timeline one description", "/api/timeline/events", { limit: 200, description: timed.id }],
  [`Timeline full text “${t1}”`, "/api/timeline/events", { limit: 200, q: t1 }],
  ["Timeline defaults", "/api/timeline/events", { limit: 200, dedupe: 1, fileOnce: 1 }],
  ["Timeline one exhibit", "/api/timeline/events", ex.length ? { limit: 200, sources: ex[Math.floor(ex.length / 2)] } : null],
  ["Lanes", "/api/timeline/lanes", { buckets: 140 }],
  [`Lanes full text “${t1}”`, "/api/timeline/lanes", { buckets: 140, q: t1 }],
  ["Count per day", "/api/timeline", { bucket: "day" }],
  ["Map", "/api/locations", {}],
  ["Files root", "/api/files", {}],
  ["Files exhibit", "/api/files", ex.length ? { dir: ex[Math.floor(ex.length / 2)] } : null],
  [`Files search “${t1}”`, "/api/files", { q: t1, recursive: "true", limit: 200 }],
  ["Relations focus", "/api/relations", {}],
  ["Relations most important", "/api/relations", { mode: "top", level: "kennung" }],
  ["Stacks", "/api/stacks", {}],
  ["Single record middle", `/api/artifacts/${Math.floor(total / 2)}`, {}],
  ["Tags", "/api/tags", {}],
  ["Activity", "/api/activity", {}],
].filter((c) => c[2] !== null);

const median = (xs) => [...xs].sort((a, b) => a - b)[Math.floor(xs.length / 2)];
async function run(path, q) {
  const t = performance.now();
  try {
    const r = await fetch(B + path + qs(q), { headers: AUTH, signal: AbortSignal.timeout(TIMEOUT) });
    const body = await r.text();
    const ms = performance.now() - t;
    let info = `HTTP ${r.status}`;
    if (r.ok) {
      try {
        const j = JSON.parse(body);
        info =
          j.total !== undefined
            ? `total=${j.total}`
            : j.points
              ? `points=${j.points.length}`
              : j.messages !== undefined
                ? `msgs=${Array.isArray(j.messages) ? j.messages.length : j.messages}`
                : j.rows
                  ? `rows=${j.rows.length}`
                  : `${(body.length / 1024).toFixed(0)} KB`;
      } catch {
        info = `${body.length} B`;
      }
    } else info += ` ${body.slice(0, 100)}`;
    return { ms, info };
  } catch {
    return { ms: TIMEOUT, info: `ABORTED after ${TIMEOUT / 1000} s` };
  }
}

const results = [];
for (const [name, path, q] of cases) {
  if (only && !only.test(name)) continue;
  const runs = [];
  let info = "";
  for (let i = 0; i < 3; i++) {
    const r = await run(path, q);
    runs.push(r.ms);
    info = r.info;
    if (r.ms >= TIMEOUT) break;
  }
  const warm = runs.length > 1 ? median(runs.slice(1)) : runs[0];
  results.push({ name, path, q, first: runs[0], warm, info });
  const flag = runs[0] > 300 ? (runs[0] > 1000 ? " !!" : " !") : "";
  console.log(
    `${name.padEnd(40)} ${(runs[0] / 1000).toFixed(3).padStart(8)} s ${(warm / 1000).toFixed(3).padStart(8)} s   ${info}${flag}`,
  );
}
if (jsonOut) (await import("node:fs")).writeFileSync(jsonOut, JSON.stringify(results, null, 2));
