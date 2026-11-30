// Diagnostic log of the agent (ADR 0090, ADR 0091 phase 3): the same JSON-lines format as the
// Rust programs (`flown6-log`), written to the file `flowN6 contribute` passes in FLOWN6_AGENT_LOG
// (`<config>/logs/flow-agent.jsonl`). No network involved; without the variable nothing is written.
//
// Fields are technical only, enforced by type: numbers, booleans and strings from fixed lists
// compiled into the agent (step names, error class names of our own code, policy levels). Never
// prompts, model answers, tool results, paths, hosts or error messages.
import { appendFileSync } from "node:fs";
import { randomBytes } from "node:crypto";
import type { StepName } from "./types.ts";

/** Strings allowed as field values: compiled in, never data. */
export type TechStr = StepName | "off" | "local" | "model" | "socket" | "dns" | "udp" | "child" | "worker" | ErrorKind;
export type ErrorKind = "Error" | "TypeError" | "RangeError" | "SyntaxError" | "AbortError" | "TimeoutError" | "other";
export type TechValue = number | boolean | TechStr;

export type Level = "error" | "warn" | "info" | "debug";

/** Stable codes of the agent (documented in docs/events.md). */
export const CODES = {
  STEP_START: { code: "agent.step_start", msg: "agent step started" },
  STEP_END: { code: "agent.step_end", msg: "agent step ended" },
  STEP_FAILED: { code: "agent.step_failed", msg: "agent step failed" },
  NET_POLICY: { code: "agent.net_policy", msg: "network guard installed" },
  NET_BLOCKED: { code: "agent.net_blocked", msg: "network guard blocked an access" },
} as const;
export type Code = (typeof CODES)[keyof typeof CODES];

const session = randomBytes(16).toString("hex");
const VERSION = "0.1.0";

/** Name of the class of an error, reduced to the known kinds. */
export function errorKind(e: unknown): ErrorKind {
  const n = e instanceof Error ? e.name : "";
  switch (n) {
    case "Error":
    case "TypeError":
    case "RangeError":
    case "SyntaxError":
    case "AbortError":
    case "TimeoutError":
      return n;
    default:
      return "other";
  }
}

/** Records an event; a failure to write never stops the agent. */
export function event(level: Level, c: Code, fields: Record<string, TechValue> = {}, file = process.env.FLOWN6_AGENT_LOG): void {
  if (!file) return;
  const line = {
    ts: new Date().toISOString(),
    level,
    code: c.code,
    msg: c.msg,
    program: "flow-agent",
    version: VERSION,
    session,
    ...(Object.keys(fields).length ? { fields } : {}),
  };
  try {
    appendFileSync(file, JSON.stringify(line) + "\n", { mode: 0o600 });
  } catch {
    // The diagnostic log does not block (ADR 0090 §3).
  }
}
