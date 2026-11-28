// Protocol between `flowN6 contribute` (Rust) and the runner (see agent/README.md).
// Version 1: stdin = one StepRequest, stdout = exactly one last line StepResult.

export type StepName = "triage" | "truth_questions" | "truth" | "write" | "handoff";

export const STEP_NAMES: readonly StepName[] = ["triage", "truth_questions", "truth", "write", "handoff"];

/** The eleven tools from section 9 – no model gets more. */
export const FLOWN6_TOOLS = [
  "flown6_run_report",
  "flown6_list_files",
  "flown6_inspect",
  "flown6_sample",
  "flown6_write_description",
  "flown6_validate",
  "flown6_ask_truth",
  "flown6_synthesize_fixture",
  "flown6_truth_extract",
  "flown6_share_package",
  "flown6_findings",
] as const;

export interface McpCommand {
  command: string;
  args: string[];
}

export interface StepRequest {
  protocol: 1;
  step: StepName;
  attempt: number;
  prompt_dir: string;
  tools: string[];
  context: Record<string, unknown>;
  mcp?: McpCommand;
  transcript?: string;
}

export interface StepResult {
  ok: boolean;
  summary: string;
  data: Record<string, unknown>;
}

/** A tool as reported by the MCP server. */
export interface McpTool {
  name: string;
  description?: string;
  inputSchema: Record<string, unknown>;
}

/** What an agent base gets for calling the tools (MCP only, nothing else). */
export interface ToolBridge {
  tools: McpTool[];
  call(name: string, args: Record<string, unknown>): Promise<{ text: string; isError: boolean }>;
}

export interface StepContext {
  request: StepRequest;
  systemPrompt: string;
  userPrompt: string;
  transcript: (entry: Record<string, unknown>) => void;
}

/** Adapter between workflow and agent base (section 9): changing the base = new implementation. */
export interface AgentRunner {
  readonly name: string;
  run(step: StepName, tools: ToolBridge, context: StepContext): Promise<StepResult>;
}
