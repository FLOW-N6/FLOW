// First clicks on a large case: every query on a freshly started viewer (nothing cached in the
// process; the case file stays in the page cache). bench-real.mjs measures queries one after
// another on one viewer, where an earlier query may already have warmed what a later one reads.
//
//   node tools/perfgen/bench-cold.mjs <flowN6> <case.db|case folder> <port> <term> [regex]
//
// <term> is a full-text term with a few thousand hits. Exhibit queries use the last exhibit of a
// case with exhibits. FLOWN6_CONFIG_DIR is set to a folder next to this run's log
// (BENCH_DIR, default the current directory). SHOWSQL=1 prints the slow statements
// (FLOWN6_SQL_TRACE=150). Three runs per query: the first one is the cold click. IDLE=<s> waits
// that long after opening before the first click (background warm-up of the viewer).
import { spawn } from "node:child_process";
import fs from "node:fs";
import path from "node:path";

const [bin, kase, port, term, only] = process.argv.slice(2);
if (!term) {
  console.error("Usage: node tools/perfgen/bench-cold.mjs <flowN6> <case> <port> <term> [regex]");
  process.exit(1);
}
const dir = path.resolve(process.env.BENCH_DIR ?? ".");
const log = path.join(dir, `bench-cold-${port}.log`);

const cases = [
  ["Timeline full text", "/api/timeline/events", { limit: 200, q: term }],
  ["Lanes full text", "/api/timeline/lanes", { buckets: 140, q: term }],
  ["Histogram full text", "/api/artifacts/histogram", { q: term, buckets: 36 }],
  ["Tree full text", "/api/tree", { q: term }],
  ["One exhibit histogram", "/api/artifacts/histogram", { sources: "EX", buckets: 36 }],
  ["One exhibit histogram defaults", "/api/artifacts/histogram", { sources: "EX", buckets: 36, dedupe: 1, fileOnce: 1 }],
  ["List defaults offset 25 %", "/api/artifacts", { dedupe: 1, fileOnce: 1, limit: 200, offset: "Q" }],
  ["List defaults offset 50 %", "/api/artifacts", { dedupe: 1, fileOnce: 1, limit: 200, offset: "H" }],
  ["List dedupe offset 50 %", "/api/artifacts", { dedupe: 1, limit: 200, offset: "H" }],
  ["List all offset 50 %", "/api/artifacts", { limit: 200, offset: "H" }],
  ["Relations focus", "/api/relations", {}],
  ["Relations focus dedupe", "/api/relations", { dedupe: 1 }],
  ["Relations top", "/api/relations", { mode: "top", level: "kennung" }],
  ["Largest offset 90 %", "/api/artifacts", { description: "BIG", limit: 200, offset: "L" }],
  ["Sort path", "/api/artifacts", { sort: "path.asc", limit: 200 }],
  ["Sort path offset 50 %", "/api/artifacts", { sort: "path.desc", limit: 200, offset: "H" }],
  ["Deleted only", "/api/artifacts", { deleted: "only", limit: 200 }],
  ["Timeline one exhibit", "/api/timeline/events", { limit: 200, sources: "EX" }],
  ["Timeline one exhibit defaults", "/api/timeline/events", { limit: 200, sources: "EX", dedupe: 1, fileOnce: 1 }],
  ["Files exhibit", "/api/files", { dir: "EX" }],
  ["Content filter", "/api/artifacts", { "f.summary": term, dedupe: 1, fileOnce: 1, limit: 200 }],
  ["Full text defaults", "/api/artifacts", { q: term, dedupe: 1, fileOnce: 1, limit: 200 }],
].filter((c) => !only || new RegExp(only).test(c[0]));

async function start() {
  const env = {
    ...process.env,
    FLOWN6_CONFIG_DIR: path.join(dir, "cfg"),
    FLOWN6_TIMING: "1",
    FLOWN6_SQL_TRACE: "150",
  };
  fs.mkdirSync(env.FLOWN6_CONFIG_DIR, { recursive: true });
  fs.writeFileSync(log, "");
  const out = fs.openSync(log, "a");
  const p = spawn(bin, ["view", kase, "--port", port, "--no-open"], { env, stdio: ["ignore", out, out] });
  for (let i = 0; i < 1500; i++) {
    await new Promise((r) => setTimeout(r, 200));
    const m = fs.readFileSync(log, "utf8").match(/http:\/\/127\.0\.0\.1:\d+\/\?t=[0-9a-f]+/);
    if (m) return { p, tok: new URL(m[0]).searchParams.get("t") };
  }
  p.kill();
  throw new Error("viewer did not start");
}

for (const [name, route, q0] of cases) {
  const { p, tok } = await start();
  try {
    const H = { Authorization: `Bearer ${tok}` };
    const B = `http://127.0.0.1:${port}`;
    const meta = await (await fetch(B + "/api/meta", { headers: H })).json();
    const total = meta.totals.artifacts;
    const exhibits = (meta.fall?.exhibits ?? []).map((e) => e.id ?? e.prefix);
    const big = [...meta.descriptions].sort((a, b) => b.count - a.count)[0];
    const q = { ...q0 };
    if (Object.values(q).includes("EX") && !exhibits.length) continue;
    for (const [k, v] of Object.entries(q)) if (v === "EX") q[k] = exhibits[exhibits.length - 1];
    if (q.description === "BIG") q.description = big.id;
    if (q.offset === "H") q.offset = Math.floor(total / 2);
    if (q.offset === "Q") q.offset = Math.floor(total / 4);
    if (q.offset === "L") q.offset = Math.floor(big.count * 0.9);
    const url = B + route + "?" + new URLSearchParams(q);
    if (process.env.IDLE) await new Promise((r) => setTimeout(r, Number(process.env.IDLE) * 1000));
    const ms = [];
    let info = "";
    for (let i = 0; i < 3; i++) {
      const t = performance.now();
      const r = await fetch(url, { headers: H });
      const b = await r.text();
      ms.push(performance.now() - t);
      try {
        const j = JSON.parse(b);
        info = j.total !== undefined ? `total=${j.total}` : `${b.length} B`;
      } catch {
        info = `HTTP ${r.status} ${b.slice(0, 80)}`;
      }
    }
    console.log(`${name.padEnd(34)} ${ms.map((x) => x.toFixed(0).padStart(6)).join(" ")} ms  ${info}`);
  } finally {
    p.kill();
    await new Promise((r) => p.on("exit", r));
  }
  if (process.env.SHOWSQL)
    for (const l of fs.readFileSync(log, "utf8").split("\n"))
      if (l.startsWith("[sql]")) console.log("    " + l.slice(0, 400));
}
