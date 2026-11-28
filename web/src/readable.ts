// Readable form of field names and values (durations, sizes, markup of the source app). Display
// only: the case file and the "Raw data" tab keep the values as stored.

import { formatBytes } from "./format";
import { t } from "./i18n";

/** "2 min 14 s", "7 h 50 min", "48 s" — from seconds. */
export function formatDuration(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds < 0) return "–";
  if (seconds < 10 && seconds % 1 !== 0) return `${seconds.toFixed(1)} s`;
  const s = Math.round(seconds);
  if (s < 60) return `${s} s`;
  const m = Math.floor(s / 60);
  if (m < 60) return s % 60 ? `${m} min ${s % 60} s` : `${m} min`;
  const h = Math.floor(m / 60);
  if (h < 48) return m % 60 ? `${h} h ${m % 60} min` : `${h} h`;
  return h % 24 ? `${Math.floor(h / 24)} d ${h % 24} h` : `${Math.floor(h / 24)} d`;
}

/** Unit suffix of a field name → seconds per unit. */
const DURATION_UNITS: Array<[RegExp, number]> = [
  [/_s$/, 1],
  [/_ms$/, 1e-3],
  [/_us$/, 1e-6],
  [/_ns$/, 1e-9]
];
const DURATION_NAME = /(^|_)(duration|runtime|elapsed|uptime|time_in_app|screen_time|usage_time)(_|$)/;

/** Seconds, if the field is a duration by its name (`duration_s`, `visit_duration_us`); otherwise null. */
export function durationField(name: string, v: unknown): number | null {
  if (typeof v !== "number" || !DURATION_NAME.test(name)) return null;
  const unit = DURATION_UNITS.find(([re]) => re.test(name));
  return unit ? v * unit[1] : null;
}

/** Labels of the Apple address book (`_$!<Work>!$_`) in the display language; unknown ones as stored. */
function appleLabel(word: string): string {
  switch (word) {
    case "Work":
      return t("Work");
    case "Home":
      return t("Home");
    case "Mobile":
      return t("Mobile");
    case "Main":
      return t("Main");
    case "Other":
      return t("Other");
    default:
      return word;
  }
}

/** `_$!<Work>!$_: +41 …` → `Work: +41 …`. */
export function cleanMarkup(s: string): string {
  return s.includes("_$!<") ? s.replace(/_\$!<([^>]+)>!\$_/g, (_, w: string) => appleLabel(w)) : s;
}

/** Field name as a label when the description gives none: without unit suffix, words apart. */
export function readableLabel(name: string): string {
  const base = name.replace(/_(s|ms|us|ns|bytes|raw)$/, (m) => (m === "_raw" ? " (raw)" : "")).replace(/_/g, " ");
  return base.charAt(0).toUpperCase() + base.slice(1);
}

/**
 * Readable value of a field, or null when the plain display is already the readable one. Only
 * what the name states for certain: durations and sizes with their unit, markup of the source app,
 * the "floating" time zone of the Apple calendar. Codes stay codes.
 */
export function readableValue(name: string, v: unknown): string | null {
  // A yes/no the description does not type (e.g. `deleted` the engine adds to file records).
  if (typeof v === "boolean") return v ? t("Yes") : t("No");
  const d = durationField(name, v);
  if (d !== null) return formatDuration(d);
  if (typeof v === "number" && /(^|_)(size|bytes)$/.test(name) && v >= 0) return formatBytes(v);
  if (typeof v === "string") {
    if (v === "_float" && /tz|zone/.test(name)) return `${t("floating (no fixed time zone)")} · _float`;
    const c = cleanMarkup(v);
    if (c !== v) return c;
  }
  return null;
}

/** Longest readable list; the rest is counted ("… 12 more"). */
const LIST_SHOWN = 50;

/**
 * Readable form of a structured value (list or object) for the detail view: one entry per line,
 * an object as "Label: value · Label: value" (empty values left out, sizes and durations in their
 * unit). Null for scalars. The "as stored" view keeps the JSON.
 */
export function readableStructured(name: string, v: unknown): string | null {
  if (v === null || typeof v !== "object") return null;
  const scalar = (k: string, x: unknown): string => readableValue(k, x) ?? (typeof x === "object" && x !== null ? JSON.stringify(x) : String(x));
  const entry = (x: unknown): string => {
    if (x === null || typeof x !== "object" || Array.isArray(x)) return Array.isArray(x) ? x.map((y) => scalar(name, y)).join(", ") : scalar(name, x);
    return Object.entries(x as Record<string, unknown>)
      .filter(([, y]) => y !== null && y !== undefined && y !== "")
      .map(([k, y]) => `${readableLabel(k)}: ${scalar(k, y)}`)
      .join(" · ");
  };
  if (!Array.isArray(v)) return entry(v);
  if (!v.length) return "–";
  // A list of scalars on one line, a list of objects one per line.
  if (v.every((x) => x === null || typeof x !== "object")) return v.map((x) => scalar(name, x)).join(", ");
  const lines = v.slice(0, LIST_SHOWN).map(entry);
  if (v.length > LIST_SHOWN) lines.push(t("… {n} more", { n: v.length - LIST_SHOWN }));
  return lines.join("\n");
}

/** Host of a web address without "www."; empty when it is none. */
export function hostOf(url: string): string {
  const m = /^[a-z][a-z0-9+.-]*:\/\/([^/?#@]*@)?([^/?#:]+)/i.exec(url.trim());
  return m ? m[2].replace(/^www\./, "") : "";
}

/** Search term in a web address (`q=`, `query=`, `search_query=`, `p=`, `text=`), decoded; empty if none. */
export function searchTermOf(url: string): { param: string; raw: string; term: string } | null {
  const q = url.indexOf("?");
  if (q < 0) return null;
  for (const part of url.slice(q + 1).split("#")[0].split("&")) {
    const eq = part.indexOf("=");
    const key = eq < 0 ? part : part.slice(0, eq);
    if (!/^(q|query|search_query|search|p|text|k|keywords?)$/i.test(key) || eq < 0) continue;
    const raw = part.slice(eq + 1);
    if (!raw) continue;
    try {
      return { param: key, raw, term: decodeURIComponent(raw.replace(/\+/g, " ")) };
    } catch {
      return { param: key, raw, term: raw };
    }
  }
  return null;
}
