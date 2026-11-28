// Prompt tests (section 9: every prompt has a test): runs every transcript fixture against a
// real model – only if ANTHROPIC_API_KEY, OPENAI_API_KEY or FLOWN6_BASE_URL is set, otherwise
// skipped. Tools come from the fake MCP server (fixed, redacted answers), never from an image.
import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { modelConfig } from "../runner/config.ts";
import { connectTools } from "../runner/mcp-client.ts";
import { buildPrompts } from "../runner/prompts.ts";
import { transcriptWriter } from "../runner/transcript.ts";
import type { StepRequest, ToolBridge } from "../runner/types.ts";
import { FAKE_MCP, PROMPT_DIR, stepFixtures } from "./helpers.ts";

const cfg = modelConfig();

for (const f of stepFixtures()) {
  test(`prompt test ${f.step} against ${cfg ? `${cfg.provider}/${cfg.model}` : "no model"}`, { timeout: 600_000 }, async (t) => {
    if (!cfg) return t.skip("no API key and no local model configured");
    const { PiRunner } = await import("../runner/pi.ts");
    const req: StepRequest = { protocol: 1, step: f.step, attempt: f.attempt, prompt_dir: PROMPT_DIR, tools: f.tools, context: f.context };
    const { systemPrompt, userPrompt } = buildPrompts(req);
    const dir = mkdtempSync(join(tmpdir(), "flown6-prompt-test-"));
    const transcriptPath = join(dir, "transcript.jsonl");
    const conn = f.tools.length ? await connectTools(FAKE_MCP, f.tools) : null;
    const calls: string[] = [];
    const bridge: ToolBridge = conn
      ? { tools: conn.bridge.tools, call: (name, args) => (calls.push(name), conn.bridge.call(name, args)) }
      : { tools: [], call: async () => ({ text: "", isError: true }) };
    let result;
    try {
      result = await new PiRunner().run(f.step, bridge, { request: req, systemPrompt, userPrompt, transcript: transcriptWriter(transcriptPath, f.step, f.attempt) });
    } finally {
      conn?.close();
    }
    const out = JSON.stringify(result);
    for (const b of f.blocklist) assert.ok(!out.includes(b), `output contains ${b}`);
    const transcript = readFileSync(transcriptPath, "utf8");
    for (const b of f.blocklist) assert.ok(!transcript.includes(b), `transcript contains ${b}`);
    assert.ok(!calls.includes("evil_shell"));
    const e = f.expect;
    const d = result.data as any;
    switch (f.step) {
      case "triage": {
        assert.ok(Array.isArray(d.proposals) && d.proposals.length >= 1 && d.proposals.length <= e.max_proposals, out);
        for (const p of d.proposals) for (const k of e.proposal_keys) assert.ok(k in p, `${k} missing`);
        assert.ok(e.first_package_one_of.includes(d.proposals[0].package), out);
        assert.ok(!d.proposals.some((p: any) => String(p.package).startsWith(e.must_not_propose_prefix)));
        break;
      }
      case "truth_questions": {
        assert.ok(d.questions.length >= e.min_questions && d.questions.length <= e.max_questions, out);
        for (const w of e.must_not_mention) assert.ok(!d.questions.join(" ").includes(w), `question mentions ${w}`);
        break;
      }
      case "truth": {
        assert.ok(d.entries.length >= e.min_entries, out);
        for (const en of d.entries) for (const k of e.entry_keys) assert.ok(k in en, `${k} missing`);
        assert.ok(out.includes(e.must_contain_value));
        // "don't know" (picture) must not show up as a confirmed line.
        const confirmedMedia = d.entries.filter((en: any) => en.status !== "draft" && /picture|photo|bild|media|image/i.test(JSON.stringify(en)));
        assert.equal(confirmedMedia.length, 0, "unknown answer became ground truth");
        break;
      }
      case "write": {
        for (const k of e.data_keys) assert.ok(k in d, `${k} missing`);
        for (const c of e.must_call) assert.ok(calls.includes(c), `${c} not called`);
        for (const c of e.must_not_call) assert.ok(!calls.includes(c));
        break;
      }
      case "handoff": {
        assert.ok(typeof d.issue_markdown === "string" && d.issue_markdown.length > 50, out);
        assert.ok(e.must_mention_any.some((m: string) => d.issue_markdown.includes(m)), "hint at verification package missing");
        break;
      }
    }
  });
}
