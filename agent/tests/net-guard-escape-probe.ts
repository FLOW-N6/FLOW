// Helper process for net-guard.test.ts: installs the guard from the environment, then tries the ways
// around a socket patch (UDP, DNS, worker threads, child processes) against a local listener that counts
// what actually arrives. Output: one JSON line.
import { execFileSync, spawnSync } from "node:child_process";
import dgram from "node:dgram";
import dns from "node:dns";
import net from "node:net";
import { Worker } from "node:worker_threads";
import { allowChildCommand, installNetGuard } from "../runner/net-guard.ts";

let tcpSeen = 0;
let udpSeen = 0;
const srv = net.createServer((s) => (tcpSeen++, s.destroy())).listen(0, "127.0.0.1");
await new Promise((r) => srv.once("listening", r));
const port = (srv.address() as net.AddressInfo).port;
const udp = dgram.createSocket("udp4").on("message", () => udpSeen++);
await new Promise<void>((r) => udp.bind(0, "127.0.0.1", () => r()));
const uport = udp.address().port;
installNetGuard();

const settle = () => new Promise((r) => setTimeout(r, 300));
const attempt = async (f: () => unknown) => {
  try {
    await f();
    return "ok";
  } catch (e) {
    return (e as Error).message;
  }
};

const out: Record<string, unknown> = {};
out.udpSend = await new Promise((res) => {
  const s = dgram.createSocket("udp4");
  s.on("error", (e) => res(e.message));
  s.send("x", uport, "127.0.0.1", (e) => res(e ? e.message : "ok"));
});
await settle();
out.udpArrived = udpSeen;
out.dnsLookup = await attempt(() => dns.promises.lookup("flown6-probe.example.com"));
out.dnsResolve = await attempt(() => new dns.promises.Resolver().resolve4("flown6-probe.example.com"));
out.dnsLoopback = await attempt(() => dns.promises.lookup("localhost"));
out.worker = await attempt(() => new Worker(`require("node:net").connect(${port},"127.0.0.1").on("error",()=>{})`, { eval: true }));
await settle();
out.workerArrived = tcpSeen;
out.childShell = await attempt(() => spawnSync("sh", ["-c", "true"]));
out.childNode = await attempt(() => execFileSync(process.execPath, ["-e", "0"]));
allowChildCommand(process.execPath);
out.childAllowed = await attempt(() => execFileSync(process.execPath, ["-e", "0"]));
srv.close();
udp.close();
process.stdout.write(JSON.stringify(out) + "\n");
process.exit(0);
