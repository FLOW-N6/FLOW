// Agent search (ADR 0045): the shapes of a search as the server runs and stores it. The loop of
// model call and tools runs on the server (`/api/agent/runs`); the page starts a search,
// follows it and may leave: the search finishes without it.

export type Step =
  | { kind: "tool_call"; at: number; name: string; args: string }
  | { kind: "tool_result"; at: number; name: string; preview: string; chars: number }
  | { kind: "llm_text"; at: number; content: string }
  | { kind: "info"; at: number; content: string }
  | { kind: "error"; at: number; content: string };

/** A model call as the server recorded it (time UTC, reported model, endpoint, hashes). */
export type Attestation = { at: number; atUtc: string; model: string | null; host: string; requestSha256: string; responseSha256: string; contentSha256: string | null };

export type Turn = {
  question: string;
  answer: string | null;
  scope: string | null;
  steps: Step[];
  error: string | null;
  status: "running" | "done" | "failed" | "cancelled";
  model: string | null;
  tokens: number | null;
  startedAt: number;
  finishedAt: number | null;
  /** Set by the server when the turn is stored: does the answer match a model call it recorded? */
  attested?: boolean;
  attestation?: Attestation;
  /** Every model call of the turn with its attestation. */
  calls?: Attestation[];
};

/** recordKeys an answer cites (`record:<key>`). */
export function citedKeys(answer: string): string[] {
  const keys = new Set<string>();
  for (const m of answer.matchAll(/\]\(record:([0-9a-f]{32}(?:\.\d{1,10})?)\)/g)) keys.add(m[1]!);
  return [...keys];
}
