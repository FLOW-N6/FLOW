// Network guard: the portable app lets the user choose the network level, the runner enforces it.
// FLOWN6_NET=off|local|model (default model): off = no TCP connection, local = loopback only,
// model = loopback + FLOWN6_NET_HOSTS (exact host name, no wildcards; if the variable is missing, the host
// of the configured model). net.Socket.prototype.connect is patched – that is where net, tls,
// http(s) and undici/fetch end up. A proxy (HTTPS_PROXY) is itself the target host and must be listed in
// FLOWN6_NET_HOSTS.
// The other ways out of the process are closed too (verified by tests/net-guard.test.ts):
// UDP (dgram send/connect) follows the same host rule; DNS queries (lookup/resolve*/reverse) are only
// answered for allowed names – otherwise a blocked name would still leave as a DNS query; worker
// threads are refused (they get a fresh, unpatched `net`; the runner uses none); child processes
// may only start commands registered with allowChildCommand (the `flowN6 mcp` server, which enforces
// FLOWN6_NET itself for its model call).
import { CODES, event } from "./diag-log.ts";
import childProcess from "node:child_process";
import dgram from "node:dgram";
import dns from "node:dns";
import { syncBuiltinESMExports } from "node:module";
import net from "node:net";
import workerThreads from "node:worker_threads";
import { modelConfig } from "./config.ts";

export type NetLevel = "off" | "local" | "model";

export interface NetPolicy {
  level: NetLevel;
  /** Additionally allowed hosts (model only), lower case. */
  hosts: string[];
}

let installed: NetPolicy | null = null;

/** The active policy (null as long as the guard is not installed – e.g. in tests). */
export function netPolicy(): NetPolicy | null {
  return installed;
}

function hostOf(url: string | undefined): string | undefined {
  if (!url) return undefined;
  try {
    return new URL(url).hostname;
  } catch {
    return undefined;
  }
}

/** Host of the configured model (same defaults as piModel). */
export function modelHosts(env: NodeJS.ProcessEnv = process.env): string[] {
  const cfg = modelConfig(env);
  if (!cfg) return [];
  const h = hostOf(cfg.baseUrl) ?? (cfg.provider === "anthropic" ? "api.anthropic.com" : cfg.provider === "openai" ? "api.openai.com" : undefined);
  return h ? [h] : [];
}

export function policyFromEnv(env: NodeJS.ProcessEnv = process.env): NetPolicy {
  const level = (env.FLOWN6_NET || "model") as NetLevel;
  if (!["off", "local", "model"].includes(level)) throw new Error(`FLOWN6_NET must be off, local or model (is: ${level})`);
  if (level !== "model") return { level, hosts: [] };
  const listed = (env.FLOWN6_NET_HOSTS ?? "").split(",").map((h) => normHost(h)).filter(Boolean);
  const hosts = env.FLOWN6_NET_HOSTS !== undefined ? listed : modelHosts(env).map(normHost);
  return { level, hosts: [...new Set(hosts)] };
}

function normHost(h: string): string {
  let s = h.trim().toLowerCase();
  if (s.startsWith("[") && s.endsWith("]")) s = s.slice(1, -1);
  if (s.endsWith(".")) s = s.slice(0, -1);
  return s;
}

export function isLoopback(host: string): boolean {
  const h = normHost(host);
  if (h === "localhost" || h === "::1") return true;
  const v4 = h.startsWith("::ffff:") ? h.slice(7) : h;
  if (net.isIPv4(v4)) return v4.startsWith("127.");
  if (net.isIPv6(h)) return /^(0{0,4}:){7}0{0,3}1$/.test(h);
  return false;
}

export function allowed(p: NetPolicy, host: string): boolean {
  if (p.level === "off") return false;
  if (isLoopback(host)) return true;
  return p.level === "model" && p.hosts.includes(normHost(host));
}

export function blockMessage(p: NetPolicy, host: string): string {
  return `Network access blocked (FLOWN6_NET=${p.level}): ${host}`;
}

/** Target from the connect arguments: host, or null for IPC (path). */
function target(args: unknown[]): string | null {
  let a: any = args[0];
  if (Array.isArray(a)) a = a[0]; // already normalized by net.connect
  if (a && typeof a === "object") {
    if (typeof a.path === "string" && a.path) return null;
    return typeof a.host === "string" && a.host ? a.host : "localhost";
  }
  if (typeof a === "string" && !/^\d+$/.test(a)) return null; // connect(path)
  return typeof args[1] === "string" && args[1] ? args[1] : "localhost";
}

const logged = new Set<string>();
const childCommands = new Set<string>();
const blockedChildren = new Set<string>();

/** Allows child processes of exactly this executable (path as passed to spawn). */
export function allowChildCommand(command: string): void {
  childCommands.add(command);
}

/** Executable of a child_process call: `file` for spawn/execFile/fork, first word for exec (shell). */
function childCommand(fn: string, args: unknown[]): string {
  const a = typeof args[0] === "string" ? args[0] : String(args[0]);
  return fn === "exec" || fn === "execSync" ? a.trim().split(/\s+/)[0] ?? "" : a;
}

/** Bridge of the network namespace (Linux, model on this machine; set by `flowN6 contribute`,
 *  ADR 0081): `FLOWN6_NET_BRIDGE=<socket>|<port>`. Inside the namespace there is no route; the
 *  bridge listens on the model's port at loopback and passes each connection to the Unix socket,
 *  which `flowN6` connects to the model and to nothing else. The `flowN6 mcp` child shares the
 *  namespace and reaches its model through the same port. */
export async function startBridge(env: NodeJS.ProcessEnv = process.env): Promise<boolean> {
  const spec = env.FLOWN6_NET_BRIDGE;
  if (!spec) return false;
  const [socket, portText] = spec.split("|");
  const port = Number(portText);
  if (!socket || !Number.isInteger(port) || port <= 0 || port > 65535) throw new Error(`FLOWN6_NET_BRIDGE unreadable: ${spec}`);
  const forward = (inside: net.Socket): void => {
    const out = net.connect(socket);
    const end = (): void => {
      inside.destroy();
      out.destroy();
    };
    inside.on("error", end).on("close", end);
    out.on("error", end).on("close", end);
    inside.pipe(out);
    out.pipe(inside);
  };
  const listen = (host: string): Promise<void> =>
    new Promise((resolve, reject) => {
      const server = net.createServer(forward);
      server.once("error", reject);
      server.listen(port, host, () => {
        server.unref();
        resolve();
      });
    });
  await listen("127.0.0.1");
  // `localhost` may resolve to ::1 first; a namespace without IPv6 has none.
  await listen("::1").catch(() => undefined);
  return true;
}

/** Hosts blocked so far (for an understandable error message instead of "Connection error."). */
export function blockedHosts(): string[] {
  return [...logged];
}

export function installNetGuard(p: NetPolicy = policyFromEnv()): NetPolicy {
  if (installed) return installed;
  installed = p;
  const deny = (host: string): Error => {
    const msg = blockMessage(p, host);
    if (!logged.has(host)) {
      logged.add(host);
      event("warn", CODES.NET_BLOCKED, { kind: "socket", policy: p.level });
      process.stderr.write(`flown6-agent: ${msg}\n`);
    }
    return new Error(msg);
  };

  const connect = net.Socket.prototype.connect;
  net.Socket.prototype.connect = function (this: net.Socket, ...args: unknown[]) {
    const host = target(args);
    if (host === null || allowed(p, host)) return (connect as any).apply(this, args);
    // destroy() reports the error asynchronously via 'error' – like a normal connection error.
    this.destroy(deny(host));
    return this;
  } as any;

  const fetch0 = globalThis.fetch;
  if (fetch0) {
    globalThis.fetch = function (input: any, init?: any) {
      const url = typeof input === "string" ? input : input instanceof URL ? input.href : input?.url;
      const host = hostOf(url);
      if (host !== undefined && !allowed(p, host)) return Promise.reject(deny(host));
      return fetch0(input, init);
    } as typeof fetch;
  }

  // UDP: same rule as TCP. send(msg, [offset, length,] port, [address,] cb) – address is the first
  // string after the numbers; without one (connected socket or default) it is localhost.
  const udpHost = (args: unknown[]): string => (args.slice(1).find((a) => typeof a === "string") as string | undefined) ?? "localhost";
  const send = dgram.Socket.prototype.send;
  dgram.Socket.prototype.send = function (this: dgram.Socket, ...args: unknown[]) {
    const connected = (() => {
      try {
        return this.remoteAddress();
      } catch {
        return null;
      }
    })();
    const host = connected ? connected.address : udpHost(args);
    if (allowed(p, host)) return (send as any).apply(this, args);
    const cb = args.find((a) => typeof a === "function") as ((e: Error) => void) | undefined;
    const e = deny(host);
    if (cb) queueMicrotask(() => cb(e));
    else queueMicrotask(() => this.emit("error", e));
  } as any;
  const udpConnect = dgram.Socket.prototype.connect;
  dgram.Socket.prototype.connect = function (this: dgram.Socket, ...args: unknown[]) {
    const host = typeof args[1] === "string" ? args[1] : "localhost";
    if (allowed(p, host)) return (udpConnect as any).apply(this, args);
    throw deny(host);
  } as any;

  // DNS: only allowed names are resolved; everything else fails like an unknown name, without a query.
  const nameOk = (name: unknown): boolean => typeof name !== "string" || allowed(p, name);
  const dnsError = (name: unknown): Error => Object.assign(deny(String(name)), { code: "ENOTFOUND", hostname: name });
  const guardDns = (obj: any, promises: boolean): void => {
    for (const k of Object.keys(obj)) {
      if (!/^(lookup|lookupService|resolve.*|reverse)$/.test(k) || typeof obj[k] !== "function") continue;
      const orig = obj[k];
      obj[k] = function (this: unknown, ...args: any[]) {
        // reverse/lookupService take an address: reverse lookups only for loopback.
        const name = args[0];
        // `lookup` of an IP literal sends no query (Node 22 binds UDP sockets to 0.0.0.0 that way);
        // connections to the address are still checked by the socket patches above.
        const literal = (k === "lookup") && typeof name === "string" && net.isIP(name) !== 0;
        if (literal || nameOk(name)) return orig.apply(this, args);
        if (promises) return Promise.reject(dnsError(name));
        const cb = args.find((a) => typeof a === "function");
        if (cb) process.nextTick(cb, dnsError(name));
        else throw dnsError(name);
      };
    }
  };
  guardDns(dns, false);
  guardDns(dns.promises, true);
  for (const R of [dns.Resolver, dns.promises.Resolver]) guardDns(R.prototype, R === dns.promises.Resolver);

  // Worker threads start with an unpatched `net`: refused.
  const Worker0 = workerThreads.Worker;
  (workerThreads as any).Worker = function Worker() {
    throw new Error(`Worker threads blocked by the network guard (FLOWN6_NET=${p.level})`);
  };
  (workerThreads as any).Worker.prototype = Worker0.prototype;

  // Child processes: only registered commands (flowN6 mcp). A shell or curl would bypass everything above.
  for (const fn of ["spawn", "spawnSync", "exec", "execSync", "execFile", "execFileSync", "fork"] as const) {
    const orig = (childProcess as any)[fn];
    (childProcess as any)[fn] = function (this: unknown, ...args: unknown[]) {
      const cmd = childCommand(fn, args);
      if (fn !== "exec" && fn !== "execSync" && childCommands.has(cmd)) return orig.apply(this, args);
      const msg = `Child process blocked by the network guard: ${cmd}`;
      if (!blockedChildren.has(cmd)) {
        blockedChildren.add(cmd);
        event("warn", CODES.NET_BLOCKED, { kind: "child", policy: p.level });
        process.stderr.write(`flown6-agent: ${msg}\n`);
      }
      throw new Error(msg);
    };
  }
  // ESM named imports (`import { spawn } from "node:child_process"`) see the patched functions only after this.
  syncBuiltinESMExports();

  const what = p.level === "off" ? "no connections" : ["loopback", ...p.hosts].join(", ");
  event("info", CODES.NET_POLICY, { policy: p.level });
  process.stderr.write(`flown6-agent: Network ${p.level} (${what})\n`);
  return p;
}
