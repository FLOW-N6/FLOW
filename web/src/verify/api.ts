// Verification on the device (ADR 0024): server mode only. The HTML export does not know it, hence
// not in the DataAdapter but as a small separate client against `/api/verification`.
import { apiRequest } from "../adapter/request";

export type CheckKind = "apps_complete" | "app_missing" | "thread_present" | "thread_count" | "thread_bounds" | "message" | "message_lookup" | "record";
export type Outcome = "ok" | "deviation" | "not_checkable";
export type Deviation = "missing" | "time" | "sender" | "direction" | "content" | "attachment" | "count" | "other";

export type PlannedCheck = {
  id: string;
  check: CheckKind;
  descriptionId: string | null;
  descriptionVersion: number | null;
  descriptionSha256: string | null;
  variant: string | null;
  app: string | null;
  appLabel: string | null;
  target: string | null;
  artifactId: number | null;
  /** Conversation `<description>|<thread>`. */
  thread: string | null;
  hint: { apps?: Array<{ package: string; name: string; count: number }>; offset?: number; reviewers?: number; pendingReviewers?: number } | null;
};

export type CheckResult = { checkId: string; outcome: Outcome; deviation: Deviation | null; appName: string | null; note: string | null; author: string; answeredAt: number };

export type Session = {
  id: number;
  uuid: string;
  source: string;
  status: "open" | "done" | "not_possible";
  author: string;
  createdAt: number;
  finishedAt: number | null;
  platform: string | null;
  osVersion: string | null;
  timezone: string | null;
  seed: number;
  plan: PlannedCheck[];
  appVersions: Record<string, string>;
  reason: string | null;
  results: CheckResult[];
  submission: string | null;
  summary: { checks: number; answered: number; ok: number; deviations: number; notCheckable: number; missingApps: number };
  submissionState: "outbox" | "sent" | null;
  outboxPath?: string;
};

export type SourceState = {
  source: string;
  label: string;
  platform: string | null;
  osVersion: string | null;
  status: "none" | "open" | "done" | "not_possible";
  session: Session | null;
};

export type Reviewer = { alias: string; name: string; organisation: string; contact: string; publicKey: string };

export type Overview = {
  available: boolean;
  reason: string | null;
  sources: SourceState[];
  reviewer: Reviewer | null;
  coverage: { generatedAt: string; entries: number } | null;
  outbox: number;
  server: string | null;
  cli: boolean;
  folder: string | null;
};

export type SyncResult = {
  uploaded: number;
  rejected: Array<{ file: string; error: string }>;
  outboxErrors: string[];
  coverage: { entries: number; generatedAt: string } | null;
  coverageError: string | null;
};

const request = <T>(method: string, url: string, body?: unknown, raw?: BodyInit) => apiRequest<T>(method, url, body, { raw });

const base = "/api/verification";

export const verify = {
  overview: () => request<Overview>("GET", base),
  session: (id: number) => request<Session>("GET", `${base}/${id}`),
  start: (b: { source: string; platform: string; osVersion: string; timezone: string }) => request<Session>("POST", `${base}/start`, b),
  notPossible: (source: string, reason: string) => request<Session>("POST", `${base}/not-possible`, { source, reason }),
  answer: (id: number, checkId: string, outcome: Outcome | null, deviation?: Deviation | null, note?: string | null) =>
    request<Session>("POST", `${base}/${id}/answer`, { checkId, outcome, deviation: deviation ?? null, note: note ?? null }),
  missingApps: (id: number, apps: string[]) => request<Session>("POST", `${base}/${id}/missing-apps`, { apps }),
  appVersion: (id: number, app: string, version: string) => request<Session>("POST", `${base}/${id}/app-version`, { app, version }),
  preview: (id: number) => request<{ submission: string }>("GET", `${base}/${id}/preview`),
  finish: (id: number) => request<Session>("POST", `${base}/${id}/finish`, {}),
  reopen: (id: number) => request<{ ok: boolean }>("POST", `${base}/${id}/reopen`, {}),
  discard: (id: number) => request<{ ok: boolean }>("DELETE", `${base}/${id}`),
  submissionUrl: (id: number) => `${base}/${id}/submission.json`,
  setReviewer: (r: { alias: string; name: string; organisation: string; contact: string }) => request<Reviewer>("POST", `${base}/reviewer`, r),
  importCoverage: (text: string) => request<{ generatedAt: string; entries: number }>("POST", `${base}/coverage`, undefined, text),
  sync: () => request<SyncResult>("POST", `${base}/sync`, {})
};

/** Verification status for the left bar; changes after each action in the flow. */
const listeners = new Set<() => void>();
export function onVerificationChange(f: () => void): () => void {
  listeners.add(f);
  return () => {
    listeners.delete(f);
  };
}
export function verificationChanged() {
  listeners.forEach((f) => f());
}
