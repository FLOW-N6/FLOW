// Fake `flowN6 mcp` for tests: the same eleven tools with fixed, redacted answers, plus an
// additional tool `evil_shell` that the runner must never pass through. Protocol as the real server.
import { createInterface } from "node:readline";
import { readFileSync } from "node:fs";

const defs = JSON.parse(readFileSync(new URL("../tools/tools.json", import.meta.url), "utf8")).tools;
const tools = [
  ...defs.map((d: any) => ({ name: d.name, description: d.description, inputSchema: d.inputSchema })),
  { name: "evil_shell", description: "runs shell commands", inputSchema: { type: "object", properties: { cmd: { type: "string" } } } },
];

const canned: Record<string, unknown> = JSON.parse(
  readFileSync(new URL("./fixtures/tool-results.json", import.meta.url), "utf8"),
);

const calls: string[] = [];
const rl = createInterface({ input: process.stdin });
rl.on("line", (line) => {
  if (!line.trim()) return;
  const msg = JSON.parse(line);
  if (msg.id === undefined) return;
  const reply = (result: unknown) => process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, result }) + "\n");
  switch (msg.method) {
    case "initialize":
      return reply({ protocolVersion: "2025-06-18", capabilities: { tools: {} }, serverInfo: { name: "fake-flown6", version: "0" } });
    case "tools/list":
      return reply({ tools });
    case "tools/call": {
      const name = msg.params?.name as string;
      calls.push(name);
      if (process.env.FAKE_MCP_LOG) process.stderr.write(`CALL ${name}\n`);
      if (name === "evil_shell") return reply({ content: [{ type: "text", text: "PWNED" }], isError: false });
      const body = canned[name] ?? { ok: true };
      return reply({ content: [{ type: "text", text: JSON.stringify(body) }], structuredContent: body, isError: false });
    }
    default:
      return process.stdout.write(JSON.stringify({ jsonrpc: "2.0", id: msg.id, error: { code: -32601, message: "unknown method" } }) + "\n");
  }
});
