// OpenCode as second choice (ADR 0001). Not wired up: `@opencode-ai/sdk` 1.19.5 starts `opencode serve`
// as an HTTP server on 127.0.0.1, and the in-process host `@opencode/sdk` 2.2.0 brings ~390 packages and
// does not document switching off the built-in tools. Whoever wants to switch implements
// `AgentRunner.run` here – the rest of the runner (prompts, MCP bridge, transcript, protocol) stays the same.
import type { AgentRunner, StepContext, StepName, StepResult, ToolBridge } from "./types.ts";

export class OpenCodeRunner implements AgentRunner {
  readonly name = "opencode";

  async run(_step: StepName, _tools: ToolBridge, _ctx: StepContext): Promise<StepResult> {
    return {
      ok: false,
      summary: "OpenCode adapter is not implemented (see docs/decisions/0001-agent-base.md); use FLOWN6_AGENT_BASE=pi",
      data: {},
    };
  }
}
