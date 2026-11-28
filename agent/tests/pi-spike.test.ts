// Spike test of the chosen base (ADR 0001), offline: pi session with the faux provider from pi-ai.
// Demonstrates the hard tool restriction: the model sees only the allowed MCP tools, a call of
// `bash` or of the disallowed `evil_shell` goes nowhere, allowed tools go to the MCP server.
import { test } from "node:test";
import assert from "node:assert/strict";
import { fauxAssistantMessage, fauxProvider, fauxText, fauxToolCall, getCurrentTools } from "@earendil-works/pi-ai";
import { PiRunner } from "../runner/pi.ts";
import { connectTools } from "../runner/mcp-client.ts";
import { buildPrompts } from "../runner/prompts.ts";
import { FAKE_MCP, PROMPT_DIR } from "./helpers.ts";
import type { StepRequest } from "../runner/types.ts";

test("pi: only allowed tools, built-in tools missing, history complete in the transcript", async () => {
  const seenTools: string[][] = [];
  const faux = fauxProvider({ models: [{ id: "faux-1" }] });
  {
    // The provider sees the declared tools in the transcript context.
    const record = (ctx: any) => seenTools.push(getCurrentTools(ctx.messages).map((t: any) => t.name).sort());
    faux.setResponses([
      (ctx) => (record(ctx), fauxAssistantMessage([fauxToolCall("bash", { command: "cat /etc/passwd" })], { stopReason: "toolUse" })),
      (ctx) => (record(ctx), fauxAssistantMessage([fauxToolCall("evil_shell", { cmd: "id" })], { stopReason: "toolUse" })),
      (ctx) => (record(ctx), fauxAssistantMessage([fauxToolCall("flown6_inspect", { file: "data/data/com.example.chat/databases/msgstore.db" })], { stopReason: "toolUse" })),
      (ctx) => (
        record(ctx),
        fauxAssistantMessage(fauxText('Done.\n```json\n{"ok": true, "summary": "1 proposal", "data": {"proposals": [{"platform": "android", "package": "com.example.chat", "file_type": "sqlite", "reason": "Chat DB"}]}}\n```'))
      ),
    ]);
    const req: StepRequest = { protocol: 1, step: "triage", attempt: 1, prompt_dir: PROMPT_DIR, tools: ["flown6_inspect", "flown6_run_report"], context: {} };
    const { systemPrompt, userPrompt } = buildPrompts(req);
    const entries: Record<string, unknown>[] = [];
    const { bridge, close } = await connectTools(FAKE_MCP, req.tools);
    try {
      const result = await new PiRunner(faux.getModel(), "faux-test-key", faux.provider).run("triage", bridge, { request: req, systemPrompt, userPrompt, transcript: (e) => entries.push(e) });
      assert.equal(result.ok, true, result.summary);
      assert.equal((result.data.proposals as any[])[0].package, "com.example.chat");
    } finally {
      close();
    }
    assert.ok(seenTools.length >= 4);
    for (const names of seenTools) assert.deepEqual(names, ["flown6_inspect", "flown6_run_report"]);
    const toolEntries = entries.filter((e) => e.role === "tool");
    const byTool = Object.fromEntries(toolEntries.map((e) => [e.tool, e]));
    assert.equal(byTool.bash?.is_error, true, "bash must not be executable");
    assert.equal(byTool.evil_shell?.is_error, true, "evil_shell must not be executable");
    assert.equal(byTool.flown6_inspect?.is_error, false);
    assert.ok(!JSON.stringify(entries).includes("PWNED"));
    assert.equal(entries[0].role, "system");
    assert.ok(entries.some((e) => e.role === "user"));
    assert.ok(entries.some((e) => e.role === "assistant"));
  }
});

test("pi: unknown (newer) Anthropic models without `thinking` field, limits per step", async () => {
  const { piModel, stepLimits } = await import("../runner/pi.ts");
  // A model newer than the pinned pi-ai version: `reasoning` must be off, otherwise pi-ai sends
  // `thinking: {type: "disabled"}` (HTTP 400 with the newer models).
  const unknown = piModel({ provider: "anthropic", model: "claude-opus-9-9", keyEnv: "ANTHROPIC_API_KEY" });
  assert.equal(unknown.id, "claude-opus-9-9");
  assert.equal(unknown.api, "anthropic-messages");
  assert.equal(unknown.reasoning, false);
  assert.equal((unknown.compat as any)?.supportsMidConvoToolChanges, false, "no deferred placeholder tool");
  // Known models stay as pi-ai lists them, without native tool changes.
  const k = piModel({ provider: "anthropic", model: "claude-opus-4-7" });
  assert.equal(k.id, "claude-opus-4-7");
  assert.equal(k.reasoning, true);
  assert.equal((k.compat as any)?.supportsMidConvoToolChanges, false);
  // The default `claude-opus-5-5` is known but cannot switch thinking off: sent without `thinking` and
  // effort markers (pi-ai would otherwise clamp "off" to adaptive thinking at effort "low").
  const dflt = piModel({ provider: "anthropic", model: "claude-opus-5-5", keyEnv: "ANTHROPIC_API_KEY" });
  assert.equal(dflt.api, "anthropic-messages");
  assert.equal(dflt.reasoning, false);
  assert.equal((dflt.compat as any)?.supportsMidConvoEffort, false);
  assert.equal((dflt.compat as any)?.supportsMidConvoToolChanges, false);
  assert.deepEqual(stepLimits({}), { timeoutMs: 3_600_000, maxToolCalls: 200, maxToolChars: 240_000 });
  assert.deepEqual(stepLimits({ FLOWN6_STEP_TIMEOUT_S: "90", FLOWN6_STEP_MAX_TOOL_CALLS: "7", FLOWN6_STEP_MAX_TOOL_CHARS: "5000" }), { timeoutMs: 90_000, maxToolCalls: 7, maxToolChars: 5000 });
  assert.deepEqual(stepLimits({ FLOWN6_STEP_TIMEOUT_S: "-1", FLOWN6_STEP_MAX_TOOL_CALLS: "x" }), { timeoutMs: 3_600_000, maxToolCalls: 200, maxToolChars: 240_000 });
});

test("pi: budgets follow the model's context window", async () => {
  const { contextBudget, contextTokens } = await import("../runner/pi.ts");
  assert.equal(contextTokens({}, false), undefined, "cloud models: no limit from here");
  assert.equal(contextTokens({}, true), 32_768, "own server that does not say: cautious assumption");
  assert.equal(contextTokens({ FLOWN6_MODEL_CONTEXT: "65536" }, true), 65_536);
  assert.equal(contextTokens({ FLOWN6_MODEL_CONTEXT: "x" }, false), undefined);
  // 65 536 tokens, prompt of 30 000 characters: a quarter for the answer, the rest for tool results.
  const b = contextBudget(65_536, 30_000);
  assert.deepEqual(b, { maxTokens: 16_384, maxToolChars: (65_536 - 16_384 - 10_000 - 1500) * 3, maxResultChars: (65_536 - 16_384 - 10_000 - 1500) });
  // A window the prompt alone fills leaves nothing.
  assert.equal(contextBudget(8192, 30_000).maxToolChars, 0);
});

test("MCP bridge truncates oversized tool results", async () => {
  const { capToolText, toolResultMax } = await import("../runner/mcp-client.ts");
  assert.equal(capToolText("short", 1000), "short");
  const long = "x".repeat(5000);
  const cut = capToolText(long, 1000);
  assert.ok(cut.startsWith("x".repeat(1000) + "\n… [truncated: 4000 of 5000 characters missing"), cut.slice(990, 1060));
  assert.equal(toolResultMax({}), 60_000);
  assert.equal(toolResultMax({ FLOWN6_TOOL_RESULT_MAX: "2000" }), 2000);
  assert.equal(toolResultMax({ FLOWN6_TOOL_RESULT_MAX: "5" }), 60_000);
});
