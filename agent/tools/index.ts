// Tool definitions as a TypeScript module (for the runner, tests and own hosts).
import { readFileSync } from "node:fs";

export interface ToolDefinition {
  name: string;
  subcommand: string;
  description: string;
  must_not: string;
  inputSchema: Record<string, unknown>;
}

export const tools: ToolDefinition[] = JSON.parse(readFileSync(new URL("./tools.json", import.meta.url), "utf8")).tools;
