// Analysis rounds of FLOW Identify in the open case (ADR 0060): new descriptions hang as a
// supplement source on the case and are verified on the device before sharing (flow from ADR 0024).
import { apiRequest } from "../adapter/request";
import { t } from "../i18n";
import { ts } from "../i18n/server";
import { url as caseUrl } from "../base";

export type RoundStatus = "pending" | "verified" | "deviation" | "not_possible" | "rejected" | "shared" | "failed";

export type Round = {
  round: number;
  exhibit: string | null;
  package: string;
  supplement: string | null;
  descriptions: Array<{ id: string; version: number | string; sha256: string }>;
  status: RoundStatus;
  attempts?: number;
  previous?: number | null;
  feedback?: unknown;
  verification: { ok?: number; deviation?: number; notCheckable?: number; deviations?: unknown[]; reason?: string | null; groundTruth?: { matched: number; entries: number } | null } | null;
  auto?: boolean;
  createdMs?: number;
  updatedMs?: number;
  /** Supplement source is attached to the case. */
  attached: boolean;
  /** Source for `/api/verification/start`. */
  source: string | null;
  session: { id: number; status: "open" | "done" | "not_possible" } | null;
  needsVerification: boolean;
};

export type Rounds = { fall: string | null; rounds: Round[] };

/** Session of `flowN6 pr --ui json` started by the viewer (ADR 0060). */
export type ShareState = {
  id: number;
  status: "running" | "asking" | "done" | "failed" | "cancelled";
  events: Array<{ t: string; text: string }>;
  next: number;
  ask: string | null;
  result: { kind?: "pr" | "issue"; url?: string } | null;
  error: string | null;
};

export type ApplyResult = {
  outcome: "verified" | "deviation" | "not_possible";
  reason: string | null;
  ok: number | null;
  deviation: number | null;
  notCheckable: number | null;
  status: RoundStatus;
  passed: boolean | null;
  groundTruth: { matched: number; entries: number } | null;
  staging: string;
};

const request = apiRequest;

export const contrib = {
  rounds: () => request<Rounds>("GET", "/api/contrib/rounds"),
  apply: (n: number, sessionId: number) => request<ApplyResult>("POST", `/api/contrib/rounds/${n}/apply`, { sessionId }),
  reject: (n: number, reason?: string) => request<{ status: "rejected"; reopen: boolean }>("POST", `/api/contrib/rounds/${n}/reject`, reason ? { reason } : {}),
  share: (n: number, issue: boolean) => request<{ id: number }>("POST", `/api/contrib/rounds/${n}/share`, { issue }),
  shareState: (id: number, since: number) => request<ShareState>("GET", `/api/contrib/session/${id}?since=${since}`),
  shareAnswer: (id: number, text: string) =>
    fetch(caseUrl(`/api/contrib/session/${id}/answer`), { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ text }) }).then(async (r) => {
      if (!r.ok) throw new Error(ts(((await r.json().catch(() => ({}))) as { error?: string }).error ?? `${r.status}`));
    }),
  shareCancel: (id: number) => fetch(caseUrl(`/api/contrib/session/${id}/cancel`), { method: "POST" }).then(() => undefined)
};

/** Requested source for "Verify results" (e.g. from the dialog when opening the case). */
let wanted: string | null = null;
const wantListeners = new Set<(s: string) => void>();
export function requestVerificationSource(source: string) {
  wanted = source;
  wantListeners.forEach((f) => f(source));
}
/** Returns the requested source once and forgets it. */
export function takeVerificationSource(): string | null {
  const s = wanted;
  wanted = null;
  return s;
}
export function onVerificationSourceRequest(f: (s: string) => void): () => void {
  wantListeners.add(f);
  return () => {
    wantListeners.delete(f);
  };
}

export function roundStatusLabel(s: RoundStatus): string {
  switch (s) {
    case "pending":
      return t("awaiting verification");
    case "verified":
      return t("verified on the device");
    case "deviation":
      return t("Mismatch");
    case "not_possible":
      return t("not verified on the device");
    case "rejected":
      return t("cancelled");
    case "shared":
      return t("shared");
    case "failed":
      return t("failed");
    default:
      return s;
  }
}
