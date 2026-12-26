// Network guard, offline: each level in its own process (the guard patches globals).
import { test } from "node:test";
import assert from "node:assert/strict";
import { spawn, spawnSync } from "node:child_process";
import { mkdtempSync, readdirSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { pathToFileURL } from "node:url";
import { AGENT_DIR } from "./helpers.ts";
import { allowed, isLoopback, policyFromEnv } from "../runner/net-guard.ts";

function cleanEnv(env: Record<string, string>): NodeJS.ProcessEnv {
  const clean = { ...process.env };
  for (const k of ["FLOWN6_NET", "FLOWN6_NET_HOSTS", "PI_OFFLINE", "PI_TELEMETRY", "PI_CODING_AGENT_DIR", "HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy", "NODE_USE_ENV_PROXY", "NODE_TEST_CONTEXT"]) delete clean[k];
  return { ...clean, ...env };
}

function probe(env: Record<string, string>, script = "net-guard-probe.ts"): { out: Record<string, any>; stderr: string } {
  const r = spawnSync(process.execPath, [join(AGENT_DIR, "tests", script)], { env: cleanEnv(env), encoding: "utf8", timeout: 20000 });
  assert.equal(r.status, 0, r.stderr);
  return { out: JSON.parse(r.stdout.trim().split("\n").pop()!), stderr: r.stderr };
}

/** `--import` takes a module specifier: a Windows path (`C:\…`) would be read as a URL with scheme `c:`. */
const PRELOAD = pathToFileURL(join(AGENT_DIR, "tests", "net-guard-preload.ts")).href;

const blocked = (level: string, host: string) => `Network access blocked (FLOWN6_NET=${level}): ${host}`;

test("net: model – loopback allowed, foreign hosts blocked (by the guard, not by DNS)", () => {
  const { out, stderr } = probe({ FLOWN6_NET: "model", FLOWN6_NET_HOSTS: "example.invalid.test" });
  assert.equal(out.loopback, "ok");
  assert.equal(out.fetch, blocked("model", "example.invalid"));
  assert.equal(out.tcp, blocked("model", "203.0.113.1"));
  assert.equal(out.rawFetch, blocked("model", "203.0.113.1"));
  assert.match(stderr, /flown6-agent: Network model \(loopback, example\.invalid\.test\)/);
  assert.equal(stderr.split(blocked("model", "203.0.113.1")).length - 1, 1, "logged only once per host");
});

test("net: off – loopback blocked too", () => {
  const { out } = probe({ FLOWN6_NET: "off" });
  assert.equal(out.loopback, blocked("off", "127.0.0.1"));
  assert.equal(out.fetch, blocked("off", "example.invalid"));
  assert.equal(out.tcp, blocked("off", "203.0.113.1"));
});

test("net: local – loopback only", () => {
  const { out } = probe({ FLOWN6_NET: "local" });
  assert.equal(out.loopback, "ok");
  assert.equal(out.fetch, blocked("local", "example.invalid"));
  assert.equal(out.tcp, blocked("local", "203.0.113.1"));
});

test("net: policy from the environment", () => {
  assert.deepEqual(policyFromEnv({}), { level: "model", hosts: [] });
  assert.deepEqual(policyFromEnv({ ANTHROPIC_API_KEY: "x" }), { level: "model", hosts: ["api.anthropic.com"] });
  assert.deepEqual(policyFromEnv({ OPENAI_API_KEY: "x" }), { level: "model", hosts: ["api.openai.com"] });
  assert.deepEqual(policyFromEnv({ FLOWN6_BASE_URL: "http://GPU-Box.lan:8080/v1" }), { level: "model", hosts: ["gpu-box.lan"] });
  assert.deepEqual(policyFromEnv({ ANTHROPIC_API_KEY: "x", FLOWN6_NET_HOSTS: " API.Anthropic.com ,proxy.lan" }), { level: "model", hosts: ["api.anthropic.com", "proxy.lan"] });
  assert.deepEqual(policyFromEnv({ ANTHROPIC_API_KEY: "x", FLOWN6_NET: "local" }), { level: "local", hosts: [] });
  assert.throws(() => policyFromEnv({ FLOWN6_NET: "all" }), /FLOWN6_NET must/);
  const p = policyFromEnv({ FLOWN6_NET_HOSTS: "api.anthropic.com" });
  assert.ok(allowed(p, "API.ANTHROPIC.COM"));
  assert.ok(!allowed(p, "evil.api.anthropic.com"), "no wildcard");
  for (const h of ["localhost", "127.0.0.1", "127.8.9.10", "::1", "[::1]", "::ffff:127.0.0.1"]) assert.ok(isLoopback(h), h);
  for (const h of ["10.0.0.1", "128.0.0.1", "localhost.evil.com", "::2"]) assert.ok(!isLoopback(h), h);
});

test("net: off – no way around the socket patch (UDP, DNS, worker threads, child processes)", () => {
  const { out } = probe({ FLOWN6_NET: "off" }, "net-guard-escape-probe.ts");
  assert.equal(out.udpSend, blocked("off", "127.0.0.1"));
  assert.equal(out.udpArrived, 0, "no UDP datagram arrived");
  assert.equal(out.dnsLookup, blocked("off", "flown6-probe.example.com"), "no DNS query for a blocked name");
  assert.equal(out.dnsResolve, blocked("off", "flown6-probe.example.com"));
  assert.equal(out.dnsLoopback, blocked("off", "localhost"));
  assert.match(out.worker, /Worker threads blocked/);
  assert.equal(out.workerArrived, 0, "no TCP connection from a worker");
  assert.equal(out.childShell, "Child process blocked by the network guard: sh");
  assert.match(out.childNode, /Child process blocked by the network guard/);
  assert.equal(out.childAllowed, "ok", "registered command (flowN6 mcp) still starts");
});

test("net: local – UDP and DNS to loopback stay possible", () => {
  const { out } = probe({ FLOWN6_NET: "local" }, "net-guard-escape-probe.ts");
  assert.equal(out.udpSend, "ok");
  assert.equal(out.udpArrived, 1);
  assert.equal(out.dnsLoopback, "ok");
  assert.equal(out.dnsLookup, blocked("local", "flown6-probe.example.com"));
});

test("net: a pi session with MCP tools works with the guard installed", () => {
  // The guard blocks child processes except the registered MCP server: pi itself must start none.
  const r = spawnSync(process.execPath, ["--import", PRELOAD, join(AGENT_DIR, "tests", "pi-spike.test.ts")], {
    env: cleanEnv({ FLOWN6_NET: "off" }),
    encoding: "utf8",
    timeout: 60000,
  });
  assert.equal(r.status, 0, r.stdout + r.stderr);
  assert.match(r.stdout, /pass [1-9]/);
  assert.match(r.stdout, /fail 0/);
  assert.doesNotMatch(r.stderr, /Child process blocked/);
});

test("net: a pi session makes no network attempt of its own and writes nothing to the home directory", () => {
  // pi's own background activity (model catalog refresh, cache warming, telemetry, version check,
  // ~/.pi/agent files) must stay off: with FLOWN6_NET=off every attempt would show up as blocked.
  const home = mkdtempSync(join(tmpdir(), "flown6-pi-home-"));
  try {
    const r = spawnSync(process.execPath, ["--import", PRELOAD, join(AGENT_DIR, "tests", "pi-spike.test.ts")], {
      env: cleanEnv({ FLOWN6_NET: "off", ANTHROPIC_API_KEY: "sk-test-not-used", OPENAI_API_KEY: "sk-test-not-used", HOME: home, USERPROFILE: home, XDG_CONFIG_HOME: join(home, ".config"), XDG_CACHE_HOME: join(home, ".cache") }),
      encoding: "utf8",
      timeout: 60000,
    });
    assert.equal(r.status, 0, r.stdout + r.stderr);
    assert.match(r.stdout, /fail 0/);
    assert.doesNotMatch(r.stderr, /Network access blocked/, r.stderr);
    assert.deepEqual(readdirSync(home, { recursive: true }), [], "nothing written below HOME");
  } finally {
    rmSync(home, { recursive: true, force: true });
  }
});

// Network namespace (ADR 0081): `flowN6 contribute` starts the runner with `unshare -rn` and a
// Unix socket that leads to the local model. Inside, the bridge makes the model's port reachable at
// loopback; everything else (here: a second port on the host's loopback) is not reachable at all.
test("net: in the network namespace only the bridged model port leads out", { skip: process.platform !== "linux" }, async (t) => {
  const probe = spawnSync("unshare", ["--user", "--map-root-user", "--net", "--", "sh", "-c", "ip link set lo up"], { encoding: "utf8" });
  if (probe.status !== 0) return t.skip(`no user/network namespace: ${probe.stderr || probe.error}`);
  const { createServer } = await import("node:net");
  const { mkdtempSync, rmSync } = await import("node:fs");
  const { tmpdir } = await import("node:os");
  const dir = mkdtempSync(join(tmpdir(), "flown6-bridge-"));
  // Outside: the "model" behind the Unix socket answers "pong"; a second TCP port must stay unreachable.
  const model = createServer((s) => s.once("data", () => s.end("pong"))).listen(join(dir, "model.sock"));
  const other = createServer((s) => s.end("other")).listen(0, "127.0.0.1");
  await new Promise((r) => other.once("listening", r));
  const otherPort = (other.address() as { port: number }).port;
  const script = `
    import net from "node:net";
    import { startBridge } from ${JSON.stringify(join(AGENT_DIR, "runner/net-guard.ts"))};
    await startBridge();
    const ask = (port) => new Promise((res) => {
      const s = net.connect(port, "127.0.0.1", () => s.write("ping"));
      let got = ""; s.on("data", (d) => (got += d)); s.on("end", () => res(got)); s.on("error", (e) => res("error " + e.code));
    });
    console.log("model:" + await ask(4711));
    console.log("other:" + await ask(${otherPort}));
    process.exit(0);`;
  try {
    const r = await new Promise<{ status: number | null; stdout: string; stderr: string }>((res) => {
      const c = spawn("unshare", ["--user", "--map-root-user", "--net", "--", "sh", "-c", 'ip link set lo up && exec "$@"', "x", process.execPath, "--input-type=module", "-e", script], {
        env: cleanEnv({ FLOWN6_NET_BRIDGE: `${join(dir, "model.sock")}|4711` })
      });
      let stdout = "", stderr = "";
      c.stdout.on("data", (d: Buffer) => (stdout += d));
      c.stderr.on("data", (d: Buffer) => (stderr += d));
      c.on("close", (status: number | null) => res({ status, stdout, stderr }));
    });
    assert.equal(r.status, 0, r.stderr);
    assert.match(r.stdout, /model:pong/);
    assert.match(r.stdout, /other:error ECONNREFUSED/);
  } finally {
    model.close();
    other.close();
    rmSync(dir, { recursive: true, force: true });
  }
});
