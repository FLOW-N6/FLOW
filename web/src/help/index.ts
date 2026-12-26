// User documentation inside the UI: short explanations of controls (tooltips) and a help panel with
// one article per program and view. Texts live in `web/public/help/<code>.json` (English `en.json`
// is the source) as flat keys:
//   "tip:<label key>"  explanation of the control whose label is that i18n key (see `keyOf`)
//   "doc:<topic>"      Markdown article; its first line `# Title` is the title
// A missing text falls back to English. In a static HTML export the files are embedded.

import { useEffect, useState } from "react";
import { getLang, keyOf, useLang, type Lang } from "../i18n";

/** Articles in reading order; `parent` groups them in the table of contents. */
export const TOPICS: Array<{ id: string; parent?: string }> = [
  { id: "overview" },
  { id: "imager" },
  { id: "imager.sources", parent: "imager" },
  { id: "imager.encryption", parent: "imager" },
  { id: "processing" },
  { id: "processing.options", parent: "processing" },
  { id: "analyse" },
  { id: "flow" },
  { id: "flow.network", parent: "flow" },
  { id: "ai", parent: "flow" },
  { id: "portable" },
  { id: "viewer" },
  { id: "viewer.data", parent: "viewer" },
  { id: "viewer.timeline", parent: "viewer" },
  { id: "viewer.files", parent: "viewer" },
  { id: "viewer.relations", parent: "viewer" },
  { id: "viewer.lists", parent: "viewer" },
  { id: "viewer.reports", parent: "viewer" },
  { id: "viewer.verify", parent: "viewer" },
  { id: "viewer.agent", parent: "viewer" },
  { id: "tags" },
  { id: "search" },
  { id: "settings" },
  { id: "shortcuts" },
  { id: "glossary" }
];

type Table = Record<string, string>;
const tables = new Map<Lang, Table>();
const loading = new Map<Lang, Promise<Table>>();
/** Not asked again before this time after a failure (`text` runs while rendering). */
const retryAt = new Map<Lang, number>();
const RETRY_MS = 15_000;
const listeners = new Set<() => void>();

function load(l: Lang): Promise<Table> {
  const done = tables.get(l);
  if (done) return Promise.resolve(done);
  let p = loading.get(l);
  if (!p) {
    if (Date.now() < (retryAt.get(l) ?? 0)) return Promise.resolve({});
    p = (async () => {
      let data: Table = {};
      try {
        const embedded = document.getElementById(`flown6-help-${l}`);
        if (embedded?.textContent) data = JSON.parse(embedded.textContent);
        else {
          const r = await fetch(`${import.meta.env.BASE_URL}help/${l}.json`);
          if (r.ok) data = await r.json();
          // No help in this language: English. Any other answer is a failure.
          else if (r.status !== 404) throw new Error(`HTTP ${r.status}`);
        }
      } catch {
        // Not kept as an empty help: tried again later.
        loading.delete(l);
        retryAt.set(l, Date.now() + RETRY_MS);
        return data;
      }
      tables.set(l, data);
      listeners.forEach((f) => f());
      return data;
    })();
    loading.set(l, p);
  }
  return p;
}

/** Loads the help of the current language (and English as fallback) in the background. */
export function prefetchHelp() {
  void load("en");
  const l = getLang();
  if (l !== "en") void load(l);
}

function text(key: string): string | undefined {
  const l = getLang();
  const own = tables.get(l)?.[key];
  if (own) return own;
  if (l !== "en" && !tables.has(l)) void load(l);
  if (!tables.has("en")) void load("en");
  return tables.get("en")?.[key];
}

/** Explanation of a control, found by its label key or its visible (translated) label. */
export function tipFor(label: string): string | undefined {
  const key = keyOf(label) ?? label;
  return text(`tip:${key}`);
}

export function article(topic: string): { title: string; body: string } | undefined {
  const md = text(`doc:${topic}`);
  if (!md) return undefined;
  const m = /^#\s+(.*)\n?/.exec(md);
  return m ? { title: m[1]!.trim(), body: md.slice(m[0].length) } : { title: topic, body: md };
}

/** Re-renders when a help file arrives or the language changes. */
export function useHelp(): number {
  const lang = useLang();
  const [n, set] = useState(0);
  useEffect(() => {
    const f = () => set((x) => x + 1);
    listeners.add(f);
    prefetchHelp();
    return () => void listeners.delete(f);
  }, [lang]);
  return n;
}

// Context: which program and view is in front, so F1 opens the matching article.
let context = "overview";
export function setHelpContext(topic: string) {
  context = topic;
}
export function helpContext(): string {
  return context;
}

// Panel state, opened from the "?" buttons or F1.
let openTopic: string | null = null;
const panelListeners = new Set<(t: string | null) => void>();
export function openHelp(topic?: string) {
  openTopic = topic ?? context;
  panelListeners.forEach((f) => f(openTopic));
}
export function closeHelp() {
  openTopic = null;
  panelListeners.forEach((f) => f(null));
}
export function usePanel(): string | null {
  const [v, set] = useState(openTopic);
  useEffect(() => {
    panelListeners.add(set);
    return () => void panelListeners.delete(set);
  }, []);
  return v;
}

// Tooltips can be switched off by experienced users; per viewer, so browser storage is enough.
const TIPS_KEY = "flown6-help-tips";
let tipsOn = (() => {
  try {
    return localStorage.getItem(TIPS_KEY) !== "0";
  } catch {
    return true;
  }
})();
export function tipsEnabled() {
  return tipsOn;
}
export function setTipsEnabled(on: boolean) {
  tipsOn = on;
  try {
    localStorage.setItem(TIPS_KEY, on ? "1" : "0");
  } catch {
    // only for this session
  }
}
