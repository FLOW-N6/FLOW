// Minimal MCP client over stdio (newline-delimited JSON-RPC 2.0): initialize, tools/list, tools/call.
// The runner talks exclusively to `flowN6 mcp` – no shell, no file system, no network.
import { spawn, type ChildProcessWithoutNullStreams } from "node:child_process";
import { createInterface } from "node:readline";
import { allowChildCommand } from "./net-guard.ts";
import type { McpCommand, McpTool, ToolBridge } from "./types.ts";

export const PROTOCOL_VERSION = "2025-06-18";

/**
 * Upper limit for a tool result in characters (FLOWN6_TOOL_RESULT_MAX, default 60 000 ≈ 15–25k tokens;
 * paths and JSON take more tokens per character than prose). Otherwise a run report or a file list of
 * a large image would blow the model's context window and let the transcript grow without limit.
 * The sum over a step is limited separately (`stepLimits().maxToolChars`).
 */
export function toolResultMax(env: NodeJS.ProcessEnv = process.env): number {
  const n = Number(env.FLOWN6_TOOL_RESULT_MAX);
  return Number.isFinite(n) && n >= 1000 ? Math.floor(n) : 60_000;
}

export function capToolText(text: string, max = toolResultMax()): string {
  if (text.length <= max) return text;
  return `${text.slice(0, max)}\n… [truncated: ${text.length - max} of ${text.length} characters missing; narrow the request, e.g. with \`package\` or \`file\`]`;
}

interface Pending {
  resolve: (v: unknown) => void;
  reject: (e: Error) => void;
}

export class McpClient {
  private proc: ChildProcessWithoutNullStreams;
  private nextId = 1;
  private pending = new Map<number, Pending>();
  private closed = false;

  constructor(cmd: McpCommand) {
    // windowsHide: the desktop app has no console; otherwise Windows opens a console window.
    // The network guard lets exactly this executable start (no shell, no other programs).
    allowChildCommand(cmd.command);
    this.proc = spawn(cmd.command, cmd.args, { stdio: ["pipe", "pipe", "pipe"], windowsHide: true });
    this.proc.stderr.on("data", (d) => process.stderr.write(d));
    const rl = createInterface({ input: this.proc.stdout });
    rl.on("line", (line) => this.onLine(line));
    this.proc.on("exit", () => this.fail(new Error("MCP server exited")));
    this.proc.on("error", (e) => this.fail(e));
    // A server that exits early (or never started) turns the next write into EPIPE; without a
    // handler that error event would crash the runner before it could print a StepResult.
    this.proc.stdin.on("error", (e) => this.fail(e));
  }

  /** The server is gone: reject everything that waits for an answer, and every later request. */
  private fail(e: Error): void {
    this.closed = true;
    for (const p of this.pending.values()) p.reject(e);
    this.pending.clear();
  }

  private onLine(line: string): void {
    if (!line.trim()) return;
    let msg: { id?: number; result?: unknown; error?: { message: string }; method?: string };
    try {
      msg = JSON.parse(line);
    } catch {
      return;
    }
    if (msg.method !== undefined && msg.id !== undefined) {
      // Server request (e.g. elicitation/create): the runner has no UI and declines.
      this.send({ jsonrpc: "2.0", id: msg.id, error: { code: -32601, message: "not supported by the runner" } });
      return;
    }
    if (msg.id === undefined) return;
    const p = this.pending.get(msg.id);
    if (!p) return;
    this.pending.delete(msg.id);
    if (msg.error) p.reject(new Error(msg.error.message));
    else p.resolve(msg.result);
  }

  private send(obj: unknown): void {
    if (!this.closed) this.proc.stdin.write(JSON.stringify(obj) + "\n");
  }

  request(method: string, params: unknown = {}): Promise<unknown> {
    if (this.closed) return Promise.reject(new Error("MCP server exited"));
    const id = this.nextId++;
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      this.send({ jsonrpc: "2.0", id, method, params });
    });
  }

  async initialize(): Promise<void> {
    await this.request("initialize", {
      protocolVersion: PROTOCOL_VERSION,
      capabilities: {},
      clientInfo: { name: "flown6-agent-runner", version: "0.1.0" },
    });
    this.send({ jsonrpc: "2.0", method: "notifications/initialized" });
  }

  async listTools(): Promise<McpTool[]> {
    const r = (await this.request("tools/list")) as { tools: McpTool[] };
    return r.tools ?? [];
  }

  async callTool(name: string, args: Record<string, unknown>): Promise<{ text: string; isError: boolean }> {
    const r = (await this.request("tools/call", { name, arguments: args })) as {
      content?: Array<{ type: string; text?: string }>;
      isError?: boolean;
    };
    const text = (r.content ?? []).filter((c) => c.type === "text").map((c) => c.text ?? "").join("\n");
    return { text: capToolText(text), isError: Boolean(r.isError) };
  }

  close(): void {
    this.closed = true;
    this.proc.stdin.end();
    this.proc.kill();
  }
}

/**
 * Connects to the MCP server and returns only the allowed tools.
 * A tool that is not on the list cannot be called either.
 */
export async function connectTools(cmd: McpCommand, allowed: string[]): Promise<{ bridge: ToolBridge; close: () => void }> {
  const client = new McpClient(cmd);
  let all: McpTool[];
  try {
    await client.initialize();
    all = await client.listTools();
  } catch (e) {
    // A server that is still running would keep the runner's event loop alive.
    client.close();
    throw e;
  }
  const allow = new Set(allowed);
  const tools = all.filter((t) => allow.has(t.name));
  const bridge: ToolBridge = {
    tools,
    call: async (name, args) => {
      if (!allow.has(name) || !tools.some((t) => t.name === name)) {
        return { text: `Tool \`${name}\` is not allowed in this step`, isError: true };
      }
      return client.callTool(name, args);
    },
  };
  return { bridge, close: () => client.close() };
}

/** Bridge without tools (steps without MCP server, tests). */
export const NO_TOOLS: ToolBridge = {
  tools: [],
  call: async (name) => ({ text: `Tool \`${name}\` not available`, isError: true }),
};
