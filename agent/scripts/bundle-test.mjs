// `npm run bundle:test`: checks the bundle without node_modules within reach (copy into a temp directory).
// 1. pi-spike.test.ts, bundled the same way, with plain `node --test`.
// 2. dist/runner/run-step.mjs: without key → "no model configured"; FLOWN6_AGENT_BASE=fake → script result.
import { spawnSync } from "node:child_process";
import { cpSync, existsSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { AGENT, bundle, piPackageJson } from "./bundle.mjs";

// Always rebuild: a dist/ left over from older sources would otherwise be tested instead of the current code.
{
  const r = spawnSync(process.execPath, [join(AGENT, "scripts/bundle.mjs")], { stdio: "inherit" });
  if (r.status !== 0) process.exit(1);
}

const tmp = mkdtempSync(join(tmpdir(), "flown6-bundle-test-"));
let failed = false;
const check = (name, ok, detail = "") => {
  console.log(`${ok ? "ok  " : "FAIL"} ${name}${ok ? "" : `\n${detail}`}`);
  if (!ok) failed = true;
};
// Without the caller's keys, proxy and network variables.
const env = { ...process.env };
for (const k of Object.keys(env)) if (/^(ANTHROPIC_|OPENAI_|FLOWN6_|PI_)|_PROXY$/i.test(k)) delete env[k];

try {
  for (let d = tmp; d !== join(d, ".."); d = join(d, "..")) {
    if (existsSync(join(d, "node_modules"))) throw new Error(`node_modules within reach: ${d}`);
  }

  // 1. pi spike against the bundle
  const spike = join(tmp, "spike");
  await bundle(join(AGENT, "tests/pi-spike.test.ts"), join(spike, "tests/pi-spike.mjs"));
  writeFileSync(join(spike, "package.json"), piPackageJson());
  cpSync(join(AGENT, "prompts"), join(spike, "prompts"), { recursive: true });
  cpSync(join(AGENT, "tests/fake-mcp-server.ts"), join(spike, "tests/fake-mcp-server.ts"));
  cpSync(join(AGENT, "tests/fixtures"), join(spike, "tests/fixtures"), { recursive: true });
  cpSync(join(AGENT, "tools/tools.json"), join(spike, "tools/tools.json"));
  const t = spawnSync(process.execPath, ["--test", "tests/pi-spike.mjs"], { cwd: spike, env, encoding: "utf8", timeout: 60000 });
  check("pi-spike (bundled)", t.status === 0, t.stdout + t.stderr);

  // 1b. the network guard, bundled: esbuild must not bypass the patches (e.g. by binding builtins early).
  const guard = join(tmp, "guard");
  await bundle(join(AGENT, "tests/net-guard-escape-probe.ts"), join(guard, "probe.mjs"));
  const g = spawnSync(process.execPath, [join(guard, "probe.mjs")], { cwd: guard, env: { ...env, FLOWN6_NET: "off" }, encoding: "utf8", timeout: 30000 });
  let gout = null;
  try {
    gout = JSON.parse(g.stdout.trim().split("\n").pop());
  } catch {}
  const gok =
    gout &&
    gout.udpArrived === 0 &&
    gout.workerArrived === 0 &&
    /blocked/.test(gout.dnsLookup) &&
    /blocked/.test(gout.childShell) &&
    gout.childAllowed === "ok";
  check("network guard (bundled): UDP, DNS, worker, child processes blocked", !!gok, g.stdout + g.stderr);

  // 2. dist/ as portable app
  const app = join(tmp, "app");
  cpSync(join(AGENT, "dist"), app, { recursive: true });
  const req = JSON.stringify({ protocol: 1, step: "triage", attempt: 1, prompt_dir: join(app, "prompts"), tools: [], context: {} });
  const run = (extra) => {
    const r = spawnSync(process.execPath, [join(app, "runner/run-step.mjs")], { cwd: tmp, env: { ...env, ...extra }, input: req, encoding: "utf8", timeout: 30000 });
    let last = null;
    try {
      last = JSON.parse(r.stdout.trim().split("\n").pop());
    } catch {}
    return { r, last, detail: `exit ${r.status}\nstdout: ${r.stdout}\nstderr: ${r.stderr}` };
  };

  const a = run({});
  check("run-step.mjs without key", a.r.status === 0 && a.last?.ok === false && /no model configured/.test(a.last.summary), a.detail);
  check("run-step.mjs reports network level", /flown6-agent: Network model \(loopback\)/.test(a.r.stderr), a.detail);

  const script = join(tmp, "fake.json");
  writeFileSync(script, JSON.stringify({ triage: { ok: true, summary: "fake ok", data: { proposals: [] } } }));
  const b = run({ FLOWN6_AGENT_BASE: "fake", FLOWN6_FAKE_SCRIPT: script, FLOWN6_NET: "off" });
  check("run-step.mjs with FLOWN6_AGENT_BASE=fake", b.r.status === 0 && b.last?.ok === true && b.last.summary === "fake ok", b.detail);
  check("run-step.mjs FLOWN6_NET=off", /flown6-agent: Network off/.test(b.r.stderr), b.detail);
} finally {
  rmSync(tmp, { recursive: true, force: true });
}
process.exit(failed ? 1 : 0);
