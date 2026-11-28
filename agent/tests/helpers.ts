import { readFileSync, readdirSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { dirname, join } from "node:path";

export const AGENT_DIR = join(dirname(fileURLToPath(import.meta.url)), "..");
export const PROMPT_DIR = join(AGENT_DIR, "prompts");
export const FIXTURE_DIR = join(AGENT_DIR, "tests", "fixtures");
export const FAKE_MCP = { command: process.execPath, args: [join(AGENT_DIR, "tests", "fake-mcp-server.ts")] };

export interface StepFixture {
  step: "triage" | "truth_questions" | "truth" | "write" | "handoff";
  attempt: number;
  tools: string[];
  context: Record<string, unknown>;
  expect: Record<string, any>;
  blocklist: string[];
}

export function stepFixtures(): StepFixture[] {
  return readdirSync(FIXTURE_DIR)
    .filter((f) => f.endsWith(".json") && f !== "tool-results.json")
    .sort()
    .map((f) => JSON.parse(readFileSync(join(FIXTURE_DIR, f), "utf8")));
}
