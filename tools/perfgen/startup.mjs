// Viewer start time: from process start to the first API response, and until the SHA-256 of the
// case file is known (it is computed in the background, ADR 0013).
//
//   node tools/perfgen/startup.mjs <flown6-binary> <case.db> [port]
import { spawn } from "node:child_process";
import { randomBytes } from "node:crypto";

const [bin, kase, port = "7899"] = process.argv.slice(2);
if (!bin || !kase) {
  console.error("Usage: node tools/perfgen/startup.mjs <flown6-binary> <case.db> [port]");
  process.exit(1);
}
const base = `http://127.0.0.1:${port}`;
const t0 = performance.now();
// Fixed access token (ADR 0086), sent as `Bearer`.
const token = randomBytes(32).toString("hex");
const headers = { Authorization: `Bearer ${token}` };
const child = spawn(bin, ["view", kase, "--no-open", "--port", port], { stdio: "ignore", env: { ...process.env, FLOWN6_LOCAL_TOKEN: token } });
const wait = (ms) => new Promise((r) => setTimeout(r, ms));
let ready = null;
let hashed = null;
for (let i = 0; i < 6000 && hashed === null; i++) {
  try {
    if (ready === null) {
      const r = await fetch(`${base}/api/tags`, { headers });
      if (r.ok) ready = performance.now() - t0;
    } else {
      const m = await (await fetch(`${base}/api/meta`, { headers })).json();
      if (m.caseSha256 || m.caseSha256 === undefined) hashed = performance.now() - t0;
    }
  } catch {
    // server not up yet
  }
  await wait(20);
}
child.kill();
console.log(`ready after ${(ready / 1000).toFixed(2)} s, SHA-256 after ${(hashed / 1000).toFixed(2)} s`);
