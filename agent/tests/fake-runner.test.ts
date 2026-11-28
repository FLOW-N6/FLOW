// FakeRunner (test runner of `flowN6 contribute`): script playback per step and attempt.
import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { FakeRunner } from "../runner/fake.ts";
import type { StepContext, StepResult, ToolBridge } from "../runner/types.ts";

function runner(script: unknown): FakeRunner {
  const path = join(mkdtempSync(join(tmpdir(), "flown6-fake-")), "script.json");
  writeFileSync(path, JSON.stringify(script));
  return new FakeRunner(path);
}

function ctx(attempt: number, log: Array<Record<string, unknown>> = []): StepContext {
  return { request: { attempt } as StepContext["request"], systemPrompt: "s", userPrompt: "u", transcript: (e) => log.push(e) };
}

const tools = {} as ToolBridge;
const ok = (summary: string): StepResult => ({ ok: true, summary, data: {} });

test("FakeRunner: arrays are read per attempt, the last entry repeats", async () => {
  const r = runner({ triage: [ok("first"), ok("second")] });
  assert.equal((await r.run("triage", tools, ctx(1))).summary, "first");
  assert.equal((await r.run("triage", tools, ctx(2))).summary, "second");
  assert.equal((await r.run("triage", tools, ctx(5))).summary, "second");
  // Attempt 0 (not used by the workflow) reads the first entry instead of nothing.
  assert.equal((await r.run("triage", tools, ctx(0))).summary, "first");
});

test("FakeRunner: an empty script list yields a failed result, and the transcript has a result line", async () => {
  const log: Array<Record<string, unknown>> = [];
  const res = await runner({ triage: [] }).run("triage", tools, ctx(1, log));
  assert.deepEqual(res, { ok: false, summary: "empty script for step triage", data: {} });
  assert.equal(log.at(-1)?.role, "assistant");
  assert.equal(log.at(-1)?.content, JSON.stringify(res));
});

test("FakeRunner: a missing step yields a failed result", async () => {
  const res = await runner({}).run("inspect", tools, ctx(1));
  assert.equal(res.ok, false);
  assert.match(res.summary, /no script for step inspect/);
});
