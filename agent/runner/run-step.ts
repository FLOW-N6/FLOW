#!/usr/bin/env node
// Entry point for `flowN6 contribute`: reads a StepRequest from stdin, runs the step with the
// chosen agent base and writes exactly one last line StepResult to stdout.
// Everything else (progress, errors) goes to stderr. Base: FLOWN6_AGENT_BASE=pi|opencode|fake.
import { CODES, errorKind, event } from "./diag-log.ts";
import { realpathSync } from "node:fs";
import { pathToFileURL } from "node:url";
import { connectTools, NO_TOOLS } from "./mcp-client.ts";
import { buildPrompts } from "./prompts.ts";
import { scrub } from "./config.ts";
import { installNetGuard, startBridge } from "./net-guard.ts";
import { transcriptWriter } from "./transcript.ts";
import { STEP_NAMES, FLOWN6_TOOLS, type AgentRunner, type StepRequest, type StepResult } from "./types.ts";

export async function selectRunner(base = process.env.FLOWN6_AGENT_BASE ?? "pi"): Promise<AgentRunner> {
  switch (base) {
    case "fake":
      return new (await import("./fake.ts")).FakeRunner();
    case "opencode":
      return new (await import("./opencode.ts")).OpenCodeRunner();
    case "pi":
      return new (await import("./pi.ts")).PiRunner();
    default:
      throw new Error(`FLOWN6_AGENT_BASE must be pi, opencode or fake (is: ${base})`);
  }
}

export function validateRequest(v: unknown): StepRequest {
  const r = v as StepRequest;
  if (!r || r.protocol !== 1) throw new Error("protocol must be 1");
  if (!STEP_NAMES.includes(r.step)) throw new Error(`unknown step: ${String(r.step)}`);
  if (!Array.isArray(r.tools)) throw new Error("tools missing");
  const allowed = new Set<string>(FLOWN6_TOOLS);
  const bad = r.tools.filter((t) => !allowed.has(t));
  if (bad.length) throw new Error(`requested tools not allowed: ${bad.join(", ")}`);
  if (typeof r.prompt_dir !== "string") throw new Error("prompt_dir missing");
  return { ...r, attempt: r.attempt ?? 1, context: r.context ?? {} };
}

export async function runStep(req: StepRequest, runner?: AgentRunner): Promise<StepResult> {
  const { systemPrompt, userPrompt } = buildPrompts(req);
  const transcript = transcriptWriter(req.transcript, req.step, req.attempt);
  const r = runner ?? (await selectRunner());
  const conn = req.mcp && req.tools.length && r.name !== "fake" ? await connectTools(req.mcp, req.tools) : null;
  const start = Date.now();
  event("info", CODES.STEP_START, { step: req.step, attempt: req.attempt ?? 1 });
  try {
    const result = await r.run(req.step, conn?.bridge ?? NO_TOOLS, { request: req, systemPrompt, userPrompt, transcript });
    event("info", CODES.STEP_END, { step: req.step, ok: result.ok, ms: Date.now() - start });
    return result;
  } finally {
    conn?.close();
  }
}

async function readStdin(): Promise<string> {
  const chunks: Buffer[] = [];
  for await (const c of process.stdin) chunks.push(c as Buffer);
  return Buffer.concat(chunks).toString("utf8");
}

async function main(): Promise<void> {
  let result: StepResult;
  try {
    // First: before any network code of the agent base (pi is only loaded in selectRunner).
    // In the network namespace (Linux) the bridge to the model comes up before that.
    await startBridge();
    installNetGuard();
    const req = validateRequest(JSON.parse(await readStdin()));
    result = await runStep(req);
  } catch (e) {
    const msg = scrub(e instanceof Error ? e.message : String(e));
    event("error", CODES.STEP_FAILED, { kind: errorKind(e) });
    process.stderr.write(`flown6-agent: ${msg}\n`);
    result = { ok: false, summary: msg, data: {} };
  }
  // The result also goes through the key filter (rule 9): an error message of the provider or the
  // model answer can quote the key, and `flowN6 contribute` shows `summary`.
  process.stdout.write(scrub(JSON.stringify(result)) + "\n");
  // The result is in `ok`; an exit code ≠ 0 only means: the runner itself is broken.
  process.exitCode = 0;
}

if (process.argv[1] && import.meta.url === pathToFileURL(realpathSync(process.argv[1])).href) {
  await main();
}
