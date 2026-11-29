// Diagnostic log of the agent (ADR 0090): technical fields only, the canary never gets in.
import { test } from "node:test";
import assert from "node:assert/strict";
import { existsSync, mkdtempSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { CODES, errorKind, event } from "../runner/diag-log.ts";
import { runStep } from "../runner/run-step.ts";
import type { AgentRunner, StepRequest } from "../runner/types.ts";

const CANARY = "CANARY-7f3a";

function logFile(): string {
  return join(mkdtempSync(join(tmpdir(), "flown6-diag-")), "flow-agent.jsonl");
}

test("event: JSON lines in the shared format, nothing without FLOWN6_AGENT_LOG", () => {
  const f = logFile();
  event("info", CODES.STEP_START, { step: "triage", attempt: 1 }, f);
  const line = JSON.parse(readFileSync(f, "utf8").trim());
  assert.equal(line.code, "agent.step_start");
  assert.equal(line.program, "flow-agent");
  assert.deepEqual(line.fields, { step: "triage", attempt: 1 });
  const none = logFile();
  event("info", CODES.STEP_START, {}, undefined);
  assert.equal(existsSync(none), false);
});

test("errorKind: class names only, never the message", () => {
  assert.equal(errorKind(new TypeError(`${CANARY} in a path`)), "TypeError");
  class Custom extends Error {}
  assert.equal(errorKind(new Custom(CANARY)), "Error");
  assert.equal(errorKind(CANARY), "other");
});

test("runStep: prompts, context and results with the canary stay out of the log", async () => {
  const f = logFile();
  process.env.FLOWN6_AGENT_LOG = f;
  try {
    const runner: AgentRunner = {
      name: "fake",
      async run() {
        return { ok: true, summary: `${CANARY} summary`, data: { path: `/cases/${CANARY}/x.db` } };
      },
    } as unknown as AgentRunner;
    const req = {
      protocol: 1,
      step: "triage",
      tools: [],
      prompt_dir: join(import.meta.dirname, "..", "..", "agent", "prompts"),
      attempt: 1,
      context: { image: `/images/${CANARY}`, note: CANARY },
    } as unknown as StepRequest;
    await runStep(req, runner).catch(() => undefined);
  } finally {
    delete process.env.FLOWN6_AGENT_LOG;
  }
  const text = existsSync(f) ? readFileSync(f, "utf8") : "";
  assert.ok(text.includes("agent.step_start"), text);
  assert.ok(!text.includes("CANARY") && !text.includes("7f3a"), text);
});
