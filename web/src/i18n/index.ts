// gettext-style localisation. The English source text in the code is the key and the English UI.
// Bundled dictionaries under `dict/` carry German, French, Italian and Spanish; all other languages
// are JSON files under `web/public/i18n/<code>.json` (`{ "<key>": "<translation>" }`), loaded when
// the language is chosen. A missing entry falls back to English (the key). Placeholders: `t("{n} entries", { n: 3 })`.
//
// The language is module-wide (like the time zone in `format.ts`); a switch re-renders the UI via
// `useLang()`. Therefore always translate while rendering, never into module-level constants.

import { saveSetting } from "../launcher/settings";
import { useEffect, useState } from "react";
import { DICT } from "./dict";

export type Lang =
  | "en" | "de" | "fr" | "it" | "es" | "pt" | "nl" | "pl" | "ru" | "uk" | "tr"
  | "ar" | "fa" | "ur" | "hi" | "bn" | "mr" | "te" | "ta" | "id" | "vi" | "zh-Hans" | "zh-Hant" | "ja" | "ko";

/** Languages whose dictionaries are part of the bundle (`dict/*.ts`). */
type Bundled = "de" | "fr" | "it" | "es";

export type LangInfo = {
  code: Lang;
  /** Native name, shown in the language picker. */
  label: string;
  /** Locale for `Intl`; Latin digits everywhere so timestamps and hashes read the same in every language. */
  locale: string;
  rtl?: boolean;
};

/** Order of the picker: English and German first, then roughly by script. */
export const LANGS: LangInfo[] = [
  { code: "en", label: "English", locale: "en-GB" },
  { code: "de", label: "Deutsch", locale: "de-CH" },
  { code: "fr", label: "Français", locale: "fr-CH" },
  { code: "it", label: "Italiano", locale: "it-CH" },
  { code: "es", label: "Español", locale: "es-ES" },
  { code: "pt", label: "Português", locale: "pt-BR" },
  { code: "nl", label: "Nederlands", locale: "nl-NL" },
  { code: "pl", label: "Polski", locale: "pl-PL" },
  { code: "tr", label: "Türkçe", locale: "tr-TR" },
  { code: "id", label: "Bahasa Indonesia", locale: "id-ID" },
  { code: "vi", label: "Tiếng Việt", locale: "vi-VN" },
  { code: "ru", label: "Русский", locale: "ru-RU" },
  { code: "uk", label: "Українська", locale: "uk-UA" },
  { code: "ar", label: "العربية", locale: "ar-u-nu-latn", rtl: true },
  { code: "fa", label: "فارسی", locale: "fa-IR-u-nu-latn", rtl: true },
  { code: "ur", label: "اردو", locale: "ur-PK-u-nu-latn", rtl: true },
  { code: "hi", label: "हिन्दी", locale: "hi-IN-u-nu-latn" },
  { code: "mr", label: "मराठी", locale: "mr-IN-u-nu-latn" },
  { code: "bn", label: "বাংলা", locale: "bn-BD-u-nu-latn" },
  { code: "te", label: "తెలుగు", locale: "te-IN-u-nu-latn" },
  { code: "ta", label: "தமிழ்", locale: "ta-IN-u-nu-latn" },
  { code: "zh-Hans", label: "简体中文", locale: "zh-CN" },
  { code: "zh-Hant", label: "繁體中文", locale: "zh-TW" },
  { code: "ja", label: "日本語", locale: "ja-JP" },
  { code: "ko", label: "한국어", locale: "ko-KR" }
];

const KEY = "flown6-lang";
export const isLang = (v: unknown): v is Lang => LANGS.some((l) => l.code === v);
const isBundled = (l: Lang): l is Bundled => l === "de" || l === "fr" || l === "it" || l === "es";
const info = (l: Lang) => LANGS.find((x) => x.code === l)!;

/** Default language is English; defaults and the user's choice come from the server (ADR 0062). */
function initial(): Lang {
  try {
    const s = localStorage.getItem(KEY);
    if (isLang(s)) return s;
  } catch {
    // no storage: default language
  }
  return "en";
}

let lang: Lang = "en";
/** Loaded table of the current non-bundled language. */
let table: Record<string, string> | null = null;
const tables = new Map<Lang, Record<string, string>>();
const listeners = new Set<(l: Lang) => void>();

/** Language file: embedded in a static HTML export, otherwise fetched from the server. */
async function fetchTable(l: Lang): Promise<Record<string, string>> {
  const cached = tables.get(l);
  if (cached) return cached;
  let data: Record<string, string> = {};
  const embedded = document.getElementById(`flown6-i18n-${l}`);
  try {
    if (embedded?.textContent) data = JSON.parse(embedded.textContent);
    else {
      const r = await fetch(`${import.meta.env.BASE_URL}i18n/${l}.json`);
      if (r.ok) data = await r.json();
      // No file for this language: English for good. Any other answer is a failure.
      else if (r.status !== 404) throw new Error(`HTTP ${r.status}`);
    }
  } catch {
    // English fallback for every text, but not kept: tried again (`retryTable`).
    return data;
  }
  tables.set(l, data);
  return data;
}

/** The language is set but its file did not load: ask again a few times, then the texts change. */
function retryTable(l: Lang, left = 5) {
  if (isBundled(l) || l === "en" || tables.has(l) || left <= 0) return;
  window.setTimeout(() => {
    if (lang !== l || pending) return;
    void fetchTable(l).then((t) => {
      if (lang !== l || pending) return;
      if (!tables.has(l)) return retryTable(l, left - 1);
      table = t;
      apply(l);
    });
  }, 5000);
}

function apply(l: Lang) {
  lang = l;
  const el = document.documentElement;
  el.lang = l;
  // Layout stays left-to-right (no mirroring); prose follows the language direction via CSS.
  if (info(l).rtl) el.dataset.rtl = "1";
  else delete el.dataset.rtl;
  listeners.forEach((f) => f(l));
}

let pending: Lang | null = null;

/** Switches the language; a non-bundled one is loaded first (the UI keeps the old one meanwhile). */
export function setLang(l: Lang): Promise<void> {
  if (l === lang && !pending) return Promise.resolve();
  pending = l;
  try {
    localStorage.setItem(KEY, l);
  } catch {
    // without storage it only applies to this session
  }
  saveSetting({ lang: l });
  const load = isBundled(l) || l === "en" ? Promise.resolve(null) : fetchTable(l);
  return load.then((t) => {
    if (pending !== l) return; // a newer choice won
    pending = null;
    table = t;
    apply(l);
    retryTable(l);
  });
}

/** Before the first render: the stored language, loaded. */
export function ready(): Promise<void> {
  const l = initial();
  if (isBundled(l) || l === "en") {
    apply(l);
    return Promise.resolve();
  }
  return fetchTable(l).then((t) => {
    table = t;
    apply(l);
    retryTable(l);
  });
}
document.documentElement.lang = lang;

export function getLang(): Lang {
  return lang;
}

/** Current language; components re-render with it (e.g. as `key`) when it changes. */
export function useLang(): Lang {
  const [l, set] = useState(lang);
  useEffect(() => {
    listeners.add(set);
    set(lang);
    return () => void listeners.delete(set);
  }, []);
  return l;
}

/** Translation of a key in the current language, `undefined` if there is none (English: the key itself). */
export function lookup(key: string): string | undefined {
  if (lang === "en") return DICT[key] ? key : undefined;
  if (isBundled(lang)) return DICT[key]?.[lang];
  return table?.[key];
}

/** Rendered text → key, so the help layer can find the explanation of a control by its label. */
const rendered = new Map<string, string>();
const RENDERED_MAX = 20_000;

export function keyOf(text: string): string | undefined {
  return rendered.get(text);
}

let plurals: { locale: string; rules: Intl.PluralRules } | null = null;

/** CLDR plural category of `n` in the display language (one, few, many, other …). */
function pluralCategory(n: number): string {
  const loc = locale();
  if (plurals?.locale !== loc) plurals = { locale: loc, rules: new Intl.PluralRules(loc) };
  return plurals.rules.select(n);
}

/**
 * ICU-style plural in a translation: `{n, plural, one {# file} few {# files} other {# files}}`.
 * `=0`, `=1` … match exact numbers first; `#` is the number as passed. Translations need it only
 * for languages with more forms than English (one/other).
 */
function expandPlurals(s: string, params: Record<string, string | number>): string {
  let out = "";
  let i = 0;
  while (i < s.length) {
    const m = /\{(\w+), plural,/.exec(s.slice(i));
    if (!m) break;
    const start = i + m.index;
    out += s.slice(i, start);
    // Find the end of the plural block (balanced braces) and its `form {text}` pairs.
    let j = start + m[0].length;
    const forms = new Map<string, string>();
    for (;;) {
      while (j < s.length && s[j] === " ") j++;
      if (s[j] === "}") {
        j++;
        break;
      }
      const sel = /^(=\d+|zero|one|two|few|many|other)\s*\{/.exec(s.slice(j));
      if (!sel) return out + s.slice(start); // malformed: leave as is
      let depth = 1;
      let k = j + sel[0].length;
      const textStart = k;
      while (k < s.length && depth) {
        if (s[k] === "{") depth++;
        else if (s[k] === "}") depth--;
        k++;
      }
      forms.set(sel[1]!, s.slice(textStart, k - 1));
      j = k;
    }
    const raw = params[m[1]!];
    const n = typeof raw === "number" ? raw : Number(String(raw).replace(/[^\d.-]/g, ""));
    const text = forms.get(`=${n}`) ?? forms.get(pluralCategory(n)) ?? forms.get("other") ?? "";
    out += text.replace(/#/g, String(raw));
    i = j;
  }
  return out + s.slice(i);
}

/** Translates a source text; `{name}` is replaced by `params.name`. */
export function t(key: string, params?: Record<string, string | number>): string {
  const s = lookup(key) ?? key;
  if (!params) {
    if (rendered.size < RENDERED_MAX) rendered.set(s, key);
    return s;
  }
  const expanded = s.includes(", plural,") ? expandPlurals(s, params) : s;
  return expanded.replace(/\{(\w+)\}/g, (m, k: string) => (k in params ? String(params[k]) : m));
}

/** Singular/plural: `tn(n, "{n} entry", "{n} entries")`; `n` is available as a placeholder. */
export function tn(n: number, one: string, many: string, params?: Record<string, string | number>): string {
  return t(n === 1 ? one : many, { n, ...params });
}

/** Locale for `Intl`/`toLocaleString`. */
export function locale(): string {
  return info(lang).locale;
}

/** Whether the current language was machine-translated (everything except English and German). */
export function machineTranslated(): boolean {
  return lang !== "en" && lang !== "de";
}
