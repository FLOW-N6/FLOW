// AI enrichment (ADR 0071): FLOW settings and models (/api/ai/*) and the enrichment of the open
// case in the viewer (/api/enrich/*).

import { apiRequest } from "../adapter/request";
import { useEffect, useState } from "react";

const request = apiRequest;

export type Provider = "off" | "local" | "endpoint" | "node";
export type TranslateApi = "libretranslate" | "openai-chat";

export type Remote = { baseUrl: string; model: string; keySet?: boolean; parallel?: number | null };

export type AiSettings = {
  enabled: boolean;
  transcription: { provider: Provider; endpoint: Remote; node: string; localModel: string; language: string; scope: "voice" | "all"; maxMinutes: number };
  translation: { provider: Provider; api: TranslateApi; endpoint: Remote; node: string; localModel: string; target: string; messages: boolean; transcripts: boolean; minChars: number };
  /** Embeddings for search by meaning (ADR 0080). */
  embeddings: { provider: Provider; endpoint: Remote; dimensions: number; images: boolean; minChars: number; instruction: string; queryInstruction: string; afterProcessing: boolean };
  afterProcessing: boolean;
  serve: { enabled: boolean; parallel: number };
  modelsDir: string;
  modelSource: string;
  device: "auto" | "cpu" | "cuda" | "metal";
  cloudConsent: Array<{ host: string; author: string; grantedMs: number }>;
};

export type AiConfig = {
  settings: AiSettings;
  persistent: boolean;
  /** No AI settings saved yet: the dialog proposes the UI language as translation target. */
  firstSetup?: boolean;
  /** Where the keys of the services go (ADR 0077). */
  keyStore: "os" | "file" | "none";
  platform: string;
  modelsDir: string | null;
  capabilities: {
    local: boolean;
    cuda?: boolean;
    metal?: boolean;
    threads?: number;
    avx?: boolean;
    ffmpeg?: string | null;
    /** whisper.cpp helper (ADR 0084); null if the folder whisper/ next to the program is missing. */
    whisperCpp?: { program: string; version: string; gpu: string | null; devices: Array<{ name: string; description: string; type: string }> } | null;
  };
  gpu: { nvidia: boolean };
  nodes: Array<{ id: string; name: string; addr: string }>;
  cloudHosts: string[];
  /** Cloud hosts of transcription/translation: every case must approve them. */
  enrichCloudHosts?: string[];
  /** Cloud host of the embedding service: every case must approve it. */
  embedCloudHosts?: string[];
  missingConsent: string[];
  netEnabled: boolean;
  serving: boolean;
  roleAi: boolean;
  busy: number;
};

export type CatalogModel = {
  id: string;
  task: "transcribe" | "translate";
  engine: string;
  title: string;
  sizeMb: number;
  ramMb?: number;
  license: string;
  note?: string;
  recommended?: "cpu" | "gpu" | "both";
  installed: boolean;
  imported?: boolean;
  modelSha256: string | null;
  partialBytes?: number;
};

export type DownloadState = { status: "running" | "done" | "failed" | "cancelled"; done: number; total: number; file?: string; error?: string; modelSha256?: string };

/** Partial settings for saving: `apiKey` only when entered (empty string deletes it). */
export type SettingsChange = Partial<Omit<AiSettings, "transcription" | "translation" | "embeddings">> & {
  embeddings?: { provider: Provider; endpoint: { baseUrl: string; model: string; apiKey?: string }; dimensions: number; images: boolean; afterProcessing: boolean };
  transcription?: Partial<AiSettings["transcription"]> & { endpoint?: Partial<Remote> & { apiKey?: string } };
  translation?: Partial<AiSettings["translation"]> & { endpoint?: Partial<Remote> & { apiKey?: string } };
};

export const aiApi = {
  config: () => request<AiConfig>("GET", "/api/ai/config"),
  save: (c: SettingsChange) => request<AiConfig>("POST", "/api/ai/config", c),
  consent: (host: string, on: boolean) => request<AiConfig>("POST", "/api/ai/consent", { host, on }),
  test: (task: "transcription" | "translation") => request<{ ok: boolean; models?: string[]; loadedMs?: number }>("POST", "/api/ai/test", { task }),
  models: () => request<{ models: CatalogModel[]; downloads: Record<string, DownloadState>; modelsDir: string | null; source: string }>("GET", "/api/ai/models"),
  download: (id: string) => request<void>("POST", "/api/ai/models/download", { id }),
  cancel: (id: string) => request<void>("POST", "/api/ai/models/cancel", { id }),
  remove: (id: string) => request<void>("POST", "/api/ai/models/delete", { id }),
  importModel: (path: string) => request<{ id: string; modelSha256: string }>("POST", "/api/ai/models/import", { path }),
  exportModel: (id: string, path: string) => request<{ path: string; size: number }>("POST", "/api/ai/models/export", { id, path })
};

// ------------------------------------------------------------------ Viewer

export type Provenance = { engine: string; model: string; modelSha256: string | null; service: string | null; params: unknown };

/** What an earlier version carries in addition (ADR 0071 addendum 2026-11-26). */
export type Replaced = { runId: number | null; replacedMs: number; replacedBy: "rerun" | "clear" | "import" };

export type TranscriptSegment = { start: number; end: number; text: string; noSpeech?: number; flags?: string[] };

export type Translation = {
  textSha256: string;
  target: string;
  kind: "message" | "transcript";
  status: "ok" | "same" | "failed" | "skipped";
  sourceLang: string | null;
  original: string;
  translated: string | null;
  provenance: Provenance;
  error: string | null;
  createdMs: number;
  /** Earlier versions, newest first. */
  history?: Array<Translation & Replaced>;
};

export type Transcript = {
  sha256: string;
  status: "ok" | "empty" | "failed" | "unsupported";
  language: string | null;
  languageProb: number | null;
  text: string | null;
  segments: TranscriptSegment[] | null;
  durationS: number | null;
  flags: string[] | null;
  provenance: Provenance;
  error: string | null;
  createdMs: number;
  translation?: Translation;
  /** Earlier versions, newest first. */
  history?: Array<Transcript & Replaced>;
};

export type EnrichCounts = { present: boolean; transcripts?: Record<string, number>; translations?: Record<string, number>; languages?: Record<string, number>; lastRun?: { id: number; startedMs: number; finishedMs: number | null; status: string; author: string; summary: unknown } | null };

export type EnrichJob = {
  status: "running" | "done" | "failed" | "cancelled";
  startedMs: number;
  finishedMs?: number;
  progress?: { phase: "transcribe" | "translate"; done: number; total: number; current: string };
  log?: string[];
  error?: string;
  summary?: { transcripts: Record<string, number>; translations: Record<string, number>; audioSeconds: number; elapsedMs: number };
};

export type EnrichStatus = {
  counts: EnrichCounts;
  job: EnrichJob | null;
  settings: { available: boolean; enabled?: boolean; active?: boolean; transcription?: Provider; translation?: Provider; target?: string; missingConsent?: string[]; cloudHosts?: string[]; caseMissingConsent?: string[]; persistent?: boolean };
  readOnly: boolean;
};

export const enrichApi = {
  status: () => request<EnrichStatus>("GET", "/api/enrich/status"),
  lookup: (media: string[], records: string[], signal?: AbortSignal) =>
    request<{ target: string; transcripts: Record<string, Transcript>; translations: Record<string, Record<string, Translation>> }>("POST", "/api/enrich/lookup", { media, records }, { signal }),
  run: (opts?: { only?: "transcribe" | "translate"; redoFailed?: boolean }) => request<{ running: boolean }>("POST", "/api/enrich/run", opts ?? {}),
  cancel: () => request<void>("POST", "/api/enrich/cancel"),
  /** Consent of this case for the enrichment's cloud services (ADR 0071). */
  consent: (on: boolean) => request<EnrichStatus["settings"]>("POST", "/api/enrich/consent", { on }),
  clear: (what: "transcripts" | "translations" | "failed" | "all") => request<{ removed: number }>("POST", "/api/enrich/clear", { what })
};

// ------------------------------------------------------------------ Shared state in the viewer

let statusCache: EnrichStatus | null = null;
let statusVersion = 0;
/** Changes with every notification (status, dialog, translation switch): makes the listeners redraw. */
let uiVersion = 0;
const listeners = new Set<() => void>();
/** Something on screen changed (dialog open, translations shown); the enrichment data did not. */
const notifyUi = () => {
  uiVersion++;
  for (const l of listeners) l();
};
/** New enrichment state: views look up again (`statusVersion` is part of their key; `forgetItems` decides what stays cached). */
const notify = () => {
  statusVersion++;
  notifyUi();
};

/** Reloads the enrichment state (after a run or clearing). `progress`: only following a running
 *  enrichment – while it runs, transcripts and translations already found stay and only items
 *  without one are asked again (otherwise, and after starting, stopping or clearing, everything). */
export function refreshEnrichment(progress = false): Promise<EnrichStatus | null> {
  return enrichApi
    .status()
    .then((s) => {
      statusCache = s;
      // Once the run has ended, everything is asked again (a record may have got a second translation).
      forgetItems(progress && s.job?.status === "running");
      notify();
      return s;
    })
    .catch(() => null);
}

/** State of the enrichment; `null` in the HTML export or before loading. */
export function useEnrichStatus(enabled = true): EnrichStatus | null {
  const [, setV] = useState(uiVersion);
  useEffect(() => {
    if (!enabled) return;
    const l = () => setV(uiVersion);
    listeners.add(l);
    if (!statusCache) void refreshEnrichment();
    return () => {
      listeners.delete(l);
    };
  }, [enabled]);
  return enabled ? statusCache : null;
}

type LookupResult = Awaited<ReturnType<typeof enrichApi.lookup>>;

/** The server answers at most this many keys of each kind per lookup. */
const LOOKUP_CHUNK = 2000;
/** Above this many remembered keys start over (memory of a long session). */
const ITEMS_MAX = 200_000;

/**
 * Per-key cache of looked-up enrichments, shared by all views. A key that was asked for and has no
 * entry is remembered as `null`, so paging through a long chat only asks for the keys that are new
 * on screen. A new status replaces the cache object: answers to lookups started before are dropped.
 */
let keyCache = {
  target: "",
  transcripts: new Map<string, Transcript | null>(),
  translations: new Map<string, Record<string, Translation> | null>()
};

/** Starts a new cache. `keepFound`: while an enrichment runs, transcripts and translations already
 *  found stay and only keys without one are asked again (a status poll would else ask the whole
 *  screen anew every 1.5 s). */
function forgetItems(keepFound: boolean) {
  const old = keyCache;
  keyCache = { target: old.target, transcripts: new Map(), translations: new Map() };
  if (keepFound && old.transcripts.size + old.translations.size < ITEMS_MAX) {
    for (const [k, v] of old.transcripts) if (v !== null) keyCache.transcripts.set(k, v);
    for (const [k, v] of old.translations) if (v !== null) keyCache.translations.set(k, v);
  }
}

/** Asks the server for all keys not yet cached, in chunks the server accepts; `signal` aborts the
 *  chunks still to come (the view moved on). */
async function lookupMissing(media: string[], records: string[], signal: AbortSignal): Promise<void> {
  if (keyCache.transcripts.size + keyCache.translations.size > ITEMS_MAX) forgetItems(false);
  const cache = keyCache;
  const m = [...new Set(media.filter((k) => !cache.transcripts.has(k)))];
  const r = [...new Set(records.filter((k) => !cache.translations.has(k)))];
  for (let i = 0; i < Math.max(m.length, r.length); i += LOOKUP_CHUNK) {
    const ms = m.slice(i, i + LOOKUP_CHUNK);
    const rs = r.slice(i, i + LOOKUP_CHUNK);
    const res = await enrichApi.lookup(ms, rs, signal);
    // A newer status (run finished, clearing) replaced the cache meanwhile: drop this answer.
    if (cache !== keyCache) return;
    cache.target = res.target;
    for (const k of ms) cache.transcripts.set(k, res.transcripts[k] ?? null);
    for (const k of rs) cache.translations.set(k, res.translations[k] ?? null);
  }
}

function fromCache(media: string[], records: string[]): LookupResult {
  const cache = keyCache;
  const transcripts: LookupResult["transcripts"] = {};
  const translations: LookupResult["translations"] = {};
  for (const k of media) {
    const v = cache.transcripts.get(k);
    if (v) transcripts[k] = v;
  }
  for (const k of records) {
    const v = cache.translations.get(k);
    if (v) translations[k] = v;
  }
  return { target: cache.target, transcripts, translations };
}

/** Transcripts of the media and translations of the records on screen (cached per key). */
export function useEnrichment(media: string[], records: string[], enabled: boolean): LookupResult | null {
  const [res, setRes] = useState<LookupResult | null>(null);
  const [, setV] = useState(uiVersion);
  const key = `${statusVersion}|${media.join(",")}|${records.join(",")}`;
  useEffect(() => {
    const l = () => setV(uiVersion);
    listeners.add(l);
    return () => {
      listeners.delete(l);
    };
  }, []);
  useEffect(() => {
    if (!enabled || (media.length === 0 && records.length === 0)) {
      setRes(null);
      return;
    }
    let alive = true;
    const ac = new AbortController();
    // A failed lookup caches nothing: the next render of the same set asks again.
    lookupMissing(media, records, ac.signal)
      .then(() => alive && setRes(fromCache(media, records)))
      .catch(() => alive && setRes(null));
    return () => {
      alive = false;
      ac.abort();
    };
  }, [key, enabled]);
  return res;
}

/** Translations in the bubbles: shown or not (per viewer session). */
let showTranslations = true;
export function useShowTranslations(): [boolean, (v: boolean) => void] {
  const [v, setV] = useState(showTranslations);
  useEffect(() => {
    const l = () => setV(showTranslations);
    listeners.add(l);
    return () => {
      listeners.delete(l);
    };
  }, []);
  return [
    v,
    (x: boolean) => {
      showTranslations = x;
      notifyUi();
    }
  ];
}

export function isAudio(mime: string | null | undefined, path?: string | null): boolean {
  if (mime) return mime.startsWith("audio/") || mime === "application/ogg";
  return /\.(opus|ogg|oga|amr|m4a|aac|wav|caf|3ga|awb|mp3|flac|spx|weba)$/i.test(path ?? "");
}

/** Language name in the UI language (ISO 639-1); unknown codes stay as they are. */
export function languageName(code: string | null | undefined, uiLang: string): string {
  if (!code) return "";
  try {
    return new Intl.DisplayNames([uiLang], { type: "language" }).of(code) ?? code;
  } catch {
    return code;
  }
}


/** Viewer › menu › AI enrichment …: open or close the dialog. */
let enrichOpen = false;
export function openEnrichDialog(on: boolean) {
  enrichOpen = on;
  notifyUi();
}
export function useEnrichDialogOpen(): boolean {
  const [, setV] = useState(uiVersion);
  useEffect(() => {
    const l = () => setV(uiVersion);
    listeners.add(l);
    return () => {
      listeners.delete(l);
    };
  }, []);
  return enrichOpen;
}
