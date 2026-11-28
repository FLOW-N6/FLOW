// FakeRunner: plays back a script (for tests of `flowN6 contribute`, without model and without network).
// FLOWN6_FAKE_SCRIPT=<json>: { "<step>": StepResult | StepResult[] } – arrays are read per attempt
// (the last entry repeats); an empty array or a missing step yields a failed StepResult.
import { readFileSync } from "node:fs";
import type { AgentRunner, StepContext, StepName, StepResult, ToolBridge } from "./types.ts";

export class FakeRunner implements AgentRunner {
  readonly name = "fake";
  private script: Record<string, StepResult | StepResult[]>;

  constructor(scriptPath = process.env.FLOWN6_FAKE_SCRIPT) {
    if (!scriptPath) throw new Error("FLOWN6_FAKE_SCRIPT missing");
    this.script = JSON.parse(readFileSync(scriptPath, "utf8"));
  }

  async run(step: StepName, _tools: ToolBridge, ctx: StepContext): Promise<StepResult> {
    ctx.transcript({ role: "system", content: ctx.systemPrompt });
    ctx.transcript({ role: "user", content: ctx.userPrompt });
    const entry = this.script[step];
    // A missing step or an empty list is a script without a result for this step: a failed step
    // (with its result line in the transcript like any other).
    const result: StepResult =
      entry === undefined
        ? { ok: false, summary: `no script for step ${step}`, data: {} }
        : !Array.isArray(entry)
          ? entry
          : entry.length === 0
            ? { ok: false, summary: `empty script for step ${step}`, data: {} }
            : // Attempt n reads entry n (1-based); later attempts repeat the last entry.
              entry[Math.min(Math.max(ctx.request.attempt, 1), entry.length) - 1]!;
    ctx.transcript({ role: "assistant", content: JSON.stringify(result) });
    return result;
  }
}
