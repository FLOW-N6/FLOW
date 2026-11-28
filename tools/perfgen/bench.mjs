// Measures the viewer API on a case generated with tools/perfgen/gen.py (3 runs each; shown are
// the first and the median of the warm runs).
//
//   node tools/perfgen/bench.mjs <viewer-url incl. ?t=token> [regex] [--json out.json]
//
// At the end a concurrency test checks that a slow query does not block fast ones.
const args = process.argv.slice(2);
// The viewer's access token (ADR 0086): from `?t=` of the printed address or FLOWN6_LOCAL_TOKEN.
const base = args[0] ? new URL(args[0]) : null;
const TOKEN = base?.searchParams.get("t") ?? process.env.FLOWN6_LOCAL_TOKEN ?? null;
const B = base ? base.origin + base.pathname.replace(/\/$/, "") : null;
const AUTH = TOKEN ? { Authorization: `Bearer ${TOKEN}` } : {};
if (!B) {
  console.error("Usage: node tools/perfgen/bench.mjs <base-url> [regex] [--json out.json]");
  process.exit(1);
}
const jsonOut = args.includes("--json") ? args[args.indexOf("--json") + 1] : null;
const only = args[1] && !args[1].startsWith("--") ? new RegExp(args[1]) : null;
const WA = "android/com.whatsapp/messages";
const CHROME = "android/com.android.chrome/visits";
const DAY = 86_400_000;
const T0 = 1_704_067_200_000;
const qs = (o) => (Object.keys(o).length ? "?" + new URLSearchParams(o).toString() : "");

// The busiest WhatsApp chat of the case (threads are keyed by the chat JID, not its subject).
const THREAD = await (async () => {
  try {
    const j = await (await fetch(`${B}/api/threads${qs({ description: WA, limit: 500 })}`, { headers: AUTH })).json();
    const best = (j.rows ?? []).reduce((a, t) => ((t.messageCount ?? 0) > (a?.messageCount ?? -1) ? t : a), null);
    return best?.key ?? `${WA}|?`;
  } catch {
    return `${WA}|?`;
  }
})();

const cases = [
  ["meta", "/api/meta", {}],
  ["tree", "/api/tree", {}],
  ["tree q", "/api/tree", { q: "nordtor" }],
  ["tree period", "/api/tree", { from: T0 + 200 * DAY, to: T0 + 230 * DAY }],
  ["List all, page 1", "/api/artifacts", { limit: 200 }],
  ["List all, offset 1 M", "/api/artifacts", { limit: 200, offset: 1_000_000 }],
  ["List all, offset 3.2 M", "/api/artifacts", { limit: 200, offset: 3_200_000 }],
  ["List WA, page 1", "/api/artifacts", { description: WA, limit: 200 }],
  ["List WA, offset 1 M", "/api/artifacts", { description: WA, limit: 200, offset: 1_000_000 }],
  ["List group communication, offset 1 M", "/api/artifacts", { group: "communication", limit: 200, offset: 1_000_000 }],
  ["List period 30 days", "/api/artifacts", { from: T0 + 200 * DAY, to: T0 + 230 * DAY, limit: 200 }],
  ["List ts.asc", "/api/artifacts", { sort: "ts.asc", limit: 200 }],
  ["Sort type", "/api/artifacts", { sort: "description.asc", limit: 200 }],
  ["Sort type, offset 2 M", "/api/artifacts", { sort: "description.desc", limit: 200, offset: 2_000_000 }],
  ["Sort path", "/api/artifacts", { sort: "path.asc", limit: 200 }],
  ["Sort WA sender", "/api/artifacts", { description: WA, sort: "d.sender.asc", limit: 200 }],
  ["Sort WA sender, page 2", "/api/artifacts", { description: WA, sort: "d.sender.asc", limit: 200, offset: 200, includeTotal: "false" }],
  ["Sort WA sender, offset 6000", "/api/artifacts", { description: WA, sort: "d.sender.asc", limit: 200, offset: 6000, includeTotal: "false" }],
  ["Sort all by d.url", "/api/artifacts", { sort: "d.url.desc", limit: 200 }],
  ["Filter content", "/api/artifacts", { "f.summary": "nordtor kaffee", limit: 200 }],
  ["Filter content, UI defaults", "/api/artifacts", { "f.summary": "hafen", dedupe: 1, fileOnce: 1, limit: 200 }],
  ["Filter content without hit", "/api/artifacts", { "f.summary": "zzzqq", limit: 200 }],
  ["Histogram filter content", "/api/artifacts/histogram", { "f.summary": "hafen", dedupe: 1, fileOnce: 1, buckets: 36 }],
  ["Filter field + sort field (WA)", "/api/artifacts", { description: WA, "f.d.sender": "4179", sort: "d.body.desc", limit: 200 }],
  ["Deleted only", "/api/artifacts", { deleted: "only", limit: 200 }],
  ["With errors only", "/api/artifacts", { errors: "only", limit: 200 }],
  ["Full text, sort type", "/api/artifacts", { q: "berg", sort: "description.asc", limit: 200 }],
  ["Tree full text + merge duplicates", "/api/tree", { q: "berg", dedupe: 1 }],
  ["Files (index)", "/api/files", {}],
  ["Full text frequent", "/api/artifacts", { q: "kaffee", limit: 200 }],
  ["Full text rare", "/api/artifacts", { q: "41790012345", limit: 200 }],
  ["Without tag", "/api/artifacts", { tagMode: "none", limit: 200 }],
  ["Histogram all", "/api/artifacts/histogram", { buckets: 36 }],
  ["Histogram WA", "/api/artifacts/histogram", { description: WA, buckets: 36 }],
  ["Histogram full text", "/api/artifacts/histogram", { q: "kaffee", buckets: 36 }],
  ["Conversations", "/api/threads", { limit: 200 }],
  ["Conversations participants", "/api/threads", { sort: "participants.asc", limit: 200 }],
  ["Conversations path", "/api/threads", { sort: "path.desc", limit: 200 }],
  ["Conversations full text", "/api/threads", { q: "kaffee", limit: 200 }],
  ["Conversations filter participants", "/api/threads", { "f.participants": "4179001", limit: 200 }],
  ["Thread head", "/api/thread", { key: THREAD }],
  ["Thread messages, page 1", "/api/thread/messages", { key: THREAD }],
  ["Thread messages, page at 20 000", "/api/thread/messages", { key: THREAD, offset: 20_000 }],
  ["Thread attachments", "/api/thread/attachments", { key: THREAD }],
  ["Messages of a chat (list)", "/api/artifacts", { thread: THREAD, limit: 200 }],
  ["Timeline page 1", "/api/timeline/events", { limit: 200 }],
  ["Timeline offset 2 M", "/api/timeline/events", { limit: 200, offset: 2_000_000 }],
  ["Timeline ts.asc", "/api/timeline/events", { limit: 200, sort: "ts.asc" }],
  ["Timeline sort time field", "/api/timeline/events", { limit: 200, sort: "field.asc" }],
  ["Timeline filter time field", "/api/timeline/events", { limit: 200, "f.field": "received" }],
  ["Timeline Chrome", "/api/timeline/events", { limit: 200, description: CHROME }],
  ["Timeline full text frequent", "/api/timeline/events", { limit: 200, q: "berg" }],
  ["Timeline full text rare", "/api/timeline/events", { limit: 200, q: "41790012345" }],
  ["Timeline filter content", "/api/timeline/events", { limit: 200, "f.summary": "hafen" }],
  ["Timeline filter content without hit", "/api/timeline/events", { limit: 200, "f.summary": "zzzqq" }],
  ["Timeline merge duplicates", "/api/timeline/events", { limit: 200, dedupe: 1 }],
  ["Timeline count per day, full text", "/api/timeline", { bucket: "day", q: "berg" }],
  ["Lanes full text", "/api/timeline/lanes", { buckets: 140, q: "berg" }],
  ["Lanes", "/api/timeline/lanes", { buckets: 140 }],
  ["Lanes 30 days", "/api/timeline/lanes", { buckets: 140, from: T0 + 200 * DAY, to: T0 + 230 * DAY }],
  ["Relations focus (first: facts + graph)", "/api/relations", {}],
  ["Relations most important, level identifier", "/api/relations", { mode: "top", level: "kennung" }],
  ["Relations scope WhatsApp", "/api/relations", { description: WA, mode: "top" }],
  ["Relations filter period 30 days", "/api/relations", { from: T0 + 200 * DAY, to: T0 + 230 * DAY, mode: "top" }],
  ["Map", "/api/locations", {}],
  ["Single record", "/api/artifacts/1500000", {}],
  ["Tags", "/api/tags", {}],
];

const median = (xs) => [...xs].sort((a, b) => a - b)[Math.floor(xs.length / 2)];
async function timed(path, q, timeout = 90_000) {
  const t = performance.now();
  try {
    const r = await fetch(B + path + qs(q), { headers: AUTH, signal: AbortSignal.timeout(timeout) });
    const body = await r.text();
    const ms = performance.now() - t;
    let info = `HTTP ${r.status}`;
    if (r.ok) {
      try {
        const j = JSON.parse(body);
        info = j.total !== undefined ? `total=${j.total}` : j.points ? `points=${j.points.length}` : j.messages !== undefined ? `msgs=${Array.isArray(j.messages) ? j.messages.length : j.messages}` : j.items ? `items=${j.items.length}` : `${(body.length / 1024).toFixed(0)} KB`;
      } catch {
        info = `${body.length} B`;
      }
    } else info += ` ${body.slice(0, 80)}`;
    return { ms, info };
  } catch {
    return { ms: timeout, info: `ABORTED after ${timeout / 1000} s` };
  }
}

const results = [];
for (const [name, path, q] of cases) {
  if (only && !only.test(name)) continue;
  const runs = [];
  let info = "";
  for (let i = 0; i < 3; i++) {
    const r = await timed(path, q);
    runs.push(r.ms);
    info = r.info;
    if (r.ms >= 90_000) break;
  }
  const warm = runs.length > 1 ? median(runs.slice(1)) : runs[0];
  results.push({ name, first: runs[0], warm, info });
  console.log(`${name.padEnd(42)} ${(runs[0] / 1000).toFixed(3).padStart(8)} s ${(warm / 1000).toFixed(3).padStart(8)} s   ${info}`);
}

if (!only) {
  // Concurrency: one expensive query (content filter, unique value, no cache) and
  // ten small queries at the same time. The longest small one is measured.
  const slow = timed("/api/artifacts", { "f.summary": `zzz-${Date.now()}`, limit: 200 });
  await new Promise((r) => setTimeout(r, 50));
  const fast = await Promise.all(Array.from({ length: 10 }, (_, i) => timed(`/api/artifacts/${1000 + i}`, {})));
  const s = await slow;
  const worst = Math.max(...fast.map((f) => f.ms));
  results.push({ name: "Concurrent: small next to slow", first: worst, warm: worst, info: `slow ${(s.ms / 1000).toFixed(2)} s` });
  console.log(`${"Concurrent: small next to slow".padEnd(42)} ${(worst / 1000).toFixed(3).padStart(8)} s            (slow ${(s.ms / 1000).toFixed(2)} s)`);
}
if (jsonOut) (await import("node:fs")).writeFileSync(jsonOut, JSON.stringify(results, null, 2));
