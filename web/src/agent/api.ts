// Agent search (ADR 0045): access to /api/agent/* and a small global state for the
// settings (sidebar, view and dialog read it).

import { apiRequest } from "../adapter/request";
import { useEffect, useState } from "react";
import { qs } from "../adapter/http";
import { api, type Query } from "../adapter";

export type AgentProvider = "anthropic" | "openai" | "local";

/** Where a saved key goes: the key store of the system, an unencrypted file, or nowhere (ADR 0077). */
export type KeyStoreKind = "os" | "file" | "none";

export type AgentConfig = {
  available: boolean;
  /** A provider and a model are chosen. Before that the server opens no connection. */
  configured: boolean;
  /** Chosen provider; while nothing is set up: what FLOW Identify uses, as a proposal ("" = none). */
  provider: AgentProvider | "";
  /** Base URL of the own server. */
  baseUrl: string;
  /** Model name per provider. */
  models: Record<string, string>;
  /** The model that is asked (with the provider's default). */
  model: string;
  defaults: { anthropic: string; openai: string };
  keySet: boolean;
  keySource: "session" | "saved" | "env" | null;
  /** Providers with a saved key (the key itself never reaches the page). */
  savedKeys: Record<string, boolean>;
  /** Address a saved key of the own server belongs to. */
  keyUrls: Record<string, string>;
  keyStore: KeyStoreKind;
  /** `windows`, `macos`, `linux` …: names the key store in the note. */
  platform: string;
  env: { anthropic: boolean; openai: boolean; local: boolean; localHost?: string | null };
  maxSteps: number;
  host: string | null;
  local: boolean | null;
  consent: { host: string; author: string; grantedAt: number } | null;
  persistent: boolean;
};

export type AgentForm = { provider: AgentProvider; baseUrl?: string; model?: string; apiKey?: string };

export type AgentTest = { ok: boolean; error?: string; ms?: number; tools?: boolean; toolsError?: string | null; model?: string; models?: string[] };

export type ConversationInfo = { id: string; title: string; author: string; createdAt: number; updatedAt: number; turns: number; shared?: boolean };

const request = <T>(method: string, url: string, body?: unknown, signal?: AbortSignal) => apiRequest<T>(method, url, body, { signal });

export const agentApi = {
  config: () => request<AgentConfig>("GET", "/api/agent/config"),
  saveConfig: (c: Partial<AgentForm & { saveKey: boolean; maxSteps: number }>) => request<AgentConfig>("POST", "/api/agent/config", c),
  forgetKey: (provider: AgentProvider) => request<AgentConfig>("POST", "/api/agent/forget-key", { provider }),
  /** "Remove setup": afterwards the server opens no connection until a model is chosen again. */
  reset: () => request<AgentConfig>("POST", "/api/agent/reset"),
  /** "Test model" with the values of the form; saves nothing and sends no case data. */
  test: (f: AgentForm) => request<AgentTest>("POST", "/api/agent/test", f),
  consent: (on: boolean) => request<AgentConfig>("POST", "/api/agent/consent", { on }),
  models: () => request<{ models: string[] }>("GET", "/api/agent/models"),
  /** Starts a search on the server. It runs there until it has an answer, also without this page. */
  startRun: (conversationId: string, question: string, scope: Query, scopeLabel: string | null) => {
    const flat: Record<string, string> = {};
    for (const [k, v] of Object.entries(scope)) if (k !== "q" && v !== undefined && v !== null && v !== "") flat[k] = String(v);
    return request<{ runId: string }>("POST", "/api/agent/runs", { conversationId, question, scope: flat, scopeLabel });
  },
  /** State of a search: the turn as far as it got. With `since` (steps the page already has) the
   *  turn carries only the steps from `stepsFrom` on; with `wait` (seconds) the server answers when
   *  something changed, at the latest after `wait`. */
  run: (id: string, signal?: AbortSignal, since?: number, wait?: number) =>
    request<{ turn: unknown; done: boolean; conversationId: string; stepsFrom?: number }>(
      "GET",
      `/api/agent/runs/${encodeURIComponent(id)}${since === undefined ? "" : `?since=${since}${wait ? `&wait=${wait}` : ""}`}`,
      undefined,
      signal
    ),
  cancelRun: (id: string) => request<void>("POST", `/api/agent/runs/${encodeURIComponent(id)}/cancel`),
  records: (keys: string[], signal?: AbortSignal, scope: Query = {}) =>
    request<{ records: Array<{ recordKey: string; id: number }> }>("GET", `/api/agent/records${qs({ ...scope, q: undefined, keys: keys.join(",") })}`, undefined, signal),
  conversations: (q: string) => request<{ conversations: ConversationInfo[] }>("GET", `/api/agent/conversations${q ? `?q=${encodeURIComponent(q)}` : ""}`),
  conversation: (id: string) => request<{ conversation: ConversationInfo; body: unknown; run?: string | null }>("GET", `/api/agent/conversations/${encodeURIComponent(id)}`),
  deleteConversation: (id: string) => request<void>("DELETE", `/api/agent/conversations/${encodeURIComponent(id)}`),
  /** Lets the others who may open the case read the conversation, or takes that back. */
  shareConversation: (id: string, shared: boolean) => request<void>("POST", `/api/agent/conversations/${encodeURIComponent(id)}/share`, { shared })
};

// ── Shared state ──

let config: AgentConfig | null = null;
let loaded = false;
const listeners = new Set<() => void>();

function emit() {
  for (const l of listeners) l();
}

export function setAgentConfig(c: AgentConfig | null) {
  config = c;
  loaded = true;
  emit();
}

/** Loads the settings once (only with a local server; without agent search: `null`). */
let pending: Promise<void> | null = null;
export function loadAgentConfig(): Promise<void> {
  // The read-only HTML export has no server: no request (on `file://` it would fail, served over
  // HTTP it would go to whatever server hosts the export).
  if (api.readOnly) {
    setAgentConfig(null);
    return Promise.resolve();
  }
  // Several components mount before the first answer: they share one request.
  pending ??= agentApi
    .config()
    .then((c) => setAgentConfig(c))
    .catch(() => setAgentConfig(null))
    .finally(() => {
      pending = null;
    });
  return pending;
}

export function useAgentConfig(): AgentConfig | null {
  const [, force] = useState(0);
  useEffect(() => {
    const l = () => force((n) => n + 1);
    listeners.add(l);
    if (!loaded) void loadAgentConfig();
    return () => {
      listeners.delete(l);
    };
  }, []);
  return config;
}

// Search text of the conversation list (search field at the top, while agent search is open).
let convSearch = "";
const searchListeners = new Set<() => void>();

export function setConversationSearch(q: string) {
  convSearch = q;
  for (const l of searchListeners) l();
}

export function useConversationSearch(): string {
  const [, force] = useState(0);
  useEffect(() => {
    const l = () => force((n) => n + 1);
    searchListeners.add(l);
    return () => {
      searchListeners.delete(l);
    };
  }, []);
  return convSearch;
}

// Settings dialog (opened from the settings menu and from the view).
let settingsOpen = false;
const dialogListeners = new Set<() => void>();

export function openAgentSettings(open = true) {
  settingsOpen = open;
  for (const l of dialogListeners) l();
}

export function useAgentSettingsOpen(): boolean {
  const [, force] = useState(0);
  useEffect(() => {
    const l = () => force((n) => n + 1);
    dialogListeners.add(l);
    return () => {
      dialogListeners.delete(l);
    };
  }, []);
  return settingsOpen;
}
