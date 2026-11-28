// staging/transcript.jsonl: everything that went to the model, and every tool result (section 9).
// Keys are removed before writing (rule 9).
import { appendFileSync, mkdirSync } from "node:fs";
import { dirname } from "node:path";
import { scrub, secretValues } from "./config.ts";

export function transcriptWriter(path: string | undefined, step: string, attempt: number): (entry: Record<string, unknown>) => void {
  const secrets = secretValues();
  if (!path) return () => {};
  mkdirSync(dirname(path), { recursive: true });
  return (entry) => {
    const line = JSON.stringify({ step, attempt, ...entry });
    appendFileSync(path, scrub(line, secrets) + "\n");
  };
}
