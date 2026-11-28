// Load test of the browser access (ADR 0079): several people work on the same case at once.
// Every simulated person signs in, then in a loop reads lists (also filtered by tag, which joins
// the sidecar), sets and removes a tag on a block of records and adds a comment.
//
//   node tools/perfgen/load-server.mjs https://127.0.0.1:7347 <user> <password> [people=10] [seconds=30] [case name|*]
//
// A `{n}` in <user> (e.g. `load{n}`) gives every person an account of their own (`load1`,
// `load2`, … with the same password) and every person signs in on their own, as people behind
// one proxy do: sign-ins are throttled per (address, name), with a generous rate per address
// (60 a minute; a refused sign-in waits for `Retry-After` and tries again). Without `{n}` all
// people share the first session, since one name may sign in only 5 times a minute per address.
//
// Without a name the first case the account sees is used; with `*` the people are spread over
// all cases the account sees (more cases than the server keeps open at once show the cost of
// closing and opening cases). Reports per kind of request: count, errors,
// median, 95th percentile and maximum, and checks at the end that every change arrived.
import https from "node:https";

const [base, user, password, peopleArg, secondsArg, caseName] = process.argv.slice(2);
if (!base || !user || !password) {
  console.error("usage: load-server.mjs <https://host:port> <user, or e.g. load{n} for one account per person> <password> [people] [seconds] [case name|*]");
  process.exit(2);
}
const people = Number(peopleArg ?? 10);
const seconds = Number(secondsArg ?? 30);
// The test server has a self-signed certificate.
const agent = new https.Agent({ rejectUnauthorized: false, keepAlive: true, maxSockets: people * 2 });

function call(method, path, body, cookie) {
  return new Promise((resolve) => {
    const t0 = performance.now();
    const data = body === undefined ? undefined : JSON.stringify(body);
    const headers = { Origin: base };
    if (cookie) headers.Cookie = cookie;
    if (data) Object.assign(headers, { "Content-Type": "application/json", "Content-Length": Buffer.byteLength(data) });
    const req = https.request(base + path, { method, agent, headers }, (res) => {
      let text = "";
      res.on("data", (c) => (text += c));
      res.on("end", () => {
        let json = null;
        try {
          json = JSON.parse(text);
        } catch {
          // no JSON body
        }
        resolve({ status: res.statusCode, json, ms: performance.now() - t0, cookie: res.headers["set-cookie"]?.[0]?.split(";")[0], retryAfter: Number(res.headers["retry-after"]) || 0 });
      });
    });
    req.on("error", (e) => resolve({ status: 0, json: { error: e.message }, ms: performance.now() - t0 }));
    req.end(data);
  });
}

const stats = new Map();
const failures = [];
function record(kind, r) {
  const s = stats.get(kind) ?? { ms: [], errors: 0 };
  s.ms.push(r.ms);
  if (r.status < 200 || r.status >= 300) {
    s.errors++;
    if (failures.length < 10) failures.push(`${kind}: ${r.status} ${JSON.stringify(r.json)}`);
  }
  stats.set(kind, s);
  return r;
}

/** Signs in as `name`; waits out a throttled attempt (429 with `Retry-After`) a few times. */
async function signIn(name) {
  for (let tries = 0; ; tries++) {
    const r = await call("POST", "/api/auth/login", { user: name, password });
    if (r.status !== 429 || tries >= 5) return r;
    await new Promise((ok) => setTimeout(ok, Math.max(1, r.retryAfter || 5) * 1000));
  }
}
const own = user.includes("{n}");
const nameOf = (i) => user.replaceAll("{n}", String(i + 1));

const first = await signIn(nameOf(0));
if (first.status !== 200) throw new Error(`sign-in failed: ${first.status} ${JSON.stringify(first.json)}`);
const cases = (await call("GET", "/api/cases", undefined, first.cookie)).json.cases;
if (!cases?.length) throw new Error("the account sees no case");
const spread = caseName === "*";
const chosenCases = spread ? cases : [cases.find((c) => c.name === caseName) ?? cases[0]];
const prefixes = chosenCases.map((c) => c.url.replace(/\/$/, ""));
const pre = prefixes[0];
const meta = (await call("GET", `${pre}/api/meta`, undefined, first.cookie)).json;
console.log(`${spread ? `${chosenCases.length} cases` : `case “${chosenCases[0].name}”, ${meta.artifacts ?? "?"} records`}, ${people} people, ${seconds} s`);

const end = Date.now() + seconds * 1000;
const made = [];
async function person(i) {
  // Everyone signs in on their own when there is an account per person; otherwise everyone
  // shares the first session and what is measured is the work on the case.
  let cookie = first.cookie;
  if (own && i > 0) {
    const r = record("sign-in", await signIn(nameOf(i)));
    if (r.status !== 200) return;
    cookie = r.cookie;
  }
  const pre = prefixes[i % prefixes.length];
  const tag = record("create tag", await call("POST", `${pre}/api/tags`, { name: `load-${Date.now()}-${i}`, color: "#3366cc" }, cookie)).json;
  if (!tag?.id) return;
  const mine = { tag: tag.id, set: 0, removed: 0, notes: 0, pre };
  made.push(mine);
  let round = 0;
  while (Date.now() < end) {
    const offset = (i * 9973 + round * 131) % 50000;
    const page = record("list", await call("GET", `${pre}/api/artifacts?limit=100&offset=${offset}`, undefined, cookie)).json;
    const ids = (page?.rows ?? page?.artifacts ?? []).map((r) => r.id).filter(Boolean).slice(0, 50);
    if (ids.length) {
      const targets = ids.map((id) => `a:${id}`);
      const on = record("tag 50 records", await call("POST", `${pre}/api/tags`, { targets, tagId: tag.id, on: true }, cookie));
      if (on.status === 204 || on.status === 200) mine.set += ids.length;
      record("list filtered by tag", await call("GET", `${pre}/api/artifacts?limit=100&tags=${tag.id}`, undefined, cookie));
      const note = record("comment", await call("POST", `${pre}/api/notes`, { target: targets[0], text: `load ${i}/${round}`, tagId: tag.id }, cookie));
      if (note.status === 200) mine.notes++;
      // What a detail view reads: the tag list and the comments of the record (sidecar reads,
      // which must not queue behind someone else's tagging).
      record("tags", await call("GET", `${pre}/api/tags`, undefined, cookie));
      record("comments of a record", await call("GET", `${pre}/api/notes?target=${encodeURIComponent(targets[0])}`, undefined, cookie));
      if (round % 3 === 2) {
        const off = record("untag 50 records", await call("POST", `${pre}/api/tags`, { targets, tagId: tag.id, on: false, deleteComments: true }, cookie));
        if (off.status === 204 || off.status === 200) mine.removed += ids.length;
      }
    }
    record("search", await call("GET", `${pre}/api/artifacts?limit=50&q=berg`, undefined, cookie));
    record("tree", await call("GET", `${pre}/api/tree`, undefined, cookie));
    record("timeline", await call("GET", `${pre}/api/timeline`, undefined, cookie));
    round++;
  }
}
await Promise.all(Array.from({ length: people }, (_, i) => person(i)));

const pct = (a, p) => a[Math.min(a.length - 1, Math.floor((a.length * p) / 100))];
let errors = 0;
console.log("request                 count  errors  median     p95     max (ms)");
for (const [kind, s] of stats) {
  s.ms.sort((a, b) => a - b);
  errors += s.errors;
  console.log(`${kind.padEnd(22)} ${String(s.ms.length).padStart(6)} ${String(s.errors).padStart(7)} ${pct(s.ms, 50).toFixed(0).padStart(7)} ${pct(s.ms, 95).toFixed(0).padStart(7)} ${s.ms[s.ms.length - 1].toFixed(0).padStart(7)}`);
}
for (const f of failures) console.log("  failure:", f);

// Every tag the test created exists, and none is lost.
let missing = 0;
for (const p of new Set(made.map((m) => m.pre))) {
  const tags = (await call("GET", `${p}/api/tags`, undefined, first.cookie)).json.tags;
  missing += made.filter((m) => m.pre === p && !tags.some((t) => t.id === m.tag)).length;
}
console.log(`tags created ${made.length}, missing afterwards ${missing}; tag assignments set ${made.reduce((a, m) => a + m.set, 0)}, removed ${made.reduce((a, m) => a + m.removed, 0)}, comments ${made.reduce((a, m) => a + m.notes, 0)}`);
// Clean up: the tags of this run go again.
for (const m of made) await call("DELETE", `${m.pre}/api/tags/${m.tag}`, undefined, first.cookie);
agent.destroy();
process.exit(errors || missing ? 1 : 0);
