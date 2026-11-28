// Helper process for net-guard.test.ts: installs the guard from the environment and tries three targets.
// Output: one JSON line { loopback, fetch, rawFetch, tcp } with "ok" or the error message.
import http from "node:http";
import net from "node:net";
import type { AddressInfo } from "node:net";
import { installNetGuard } from "../runner/net-guard.ts";

const server = http.createServer((_q, r) => r.end("hallo")).listen(0, "127.0.0.1");
await new Promise((r) => server.once("listening", r));
const port = (server.address() as AddressInfo).port;
const rawFetch = globalThis.fetch; // unwrapped: checks the socket patch below undici
installNetGuard();

const attempt = async (f: () => Promise<unknown>) => {
  try {
    await f();
    return "ok";
  } catch (e) {
    return (e as Error).message;
  }
};

const result = {
  loopback: await attempt(async () => {
    const r = await fetch(`http://127.0.0.1:${port}/`);
    if ((await r.text()) !== "hallo") throw new Error("wrong answer");
  }),
  fetch: await attempt(() => fetch("http://example.invalid/")),
  rawFetch: await attempt(() => rawFetch("https://203.0.113.1/").catch((e) => Promise.reject(e.cause ?? e))),
  tcp: await attempt(
    () =>
      new Promise<void>((resolve, reject) => {
        const s = net.connect({ host: "203.0.113.1", port: 9 });
        s.setTimeout(3000, () => (s.destroy(), reject(new Error("timeout"))));
        s.once("connect", () => (s.destroy(), resolve()));
        s.once("error", reject);
      }),
  ),
};
server.close();
process.stdout.write(JSON.stringify(result) + "\n");
