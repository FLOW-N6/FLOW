// Display formats. The case file stores UTC; displayed is UTC (default) or any IANA time zone
// chosen in the settings (ADR 0062, addendum 2026-11-27). Date filters are interpreted in the same
// zone, and every time names its zone.

import { rawRange } from "./timeRange";
import { getLang, locale, t, type Lang } from "./i18n";

/** An IANA time zone name ("UTC", "Europe/Zurich", "America/Sao_Paulo"). */
export type Zone = string;
let zone: Zone = "UTC";

export function getZone(): Zone {
  return zone;
}

/** The zone in its canonical spelling ("europe/zurich" → "Europe/Zurich", "Etc/UTC" → "UTC"), or
 *  null if `Intl` does not know it. */
export function canonicalZone(z: unknown): Zone | null {
  if (typeof z !== "string") return null;
  const name = z.trim();
  if (!name || name.length > 64) return null;
  try {
    const resolved = new Intl.DateTimeFormat("en", { timeZone: name }).resolvedOptions().timeZone;
    return resolved === "Etc/UTC" || resolved === "Etc/GMT" || resolved === "UTC" ? "UTC" : resolved;
  } catch {
    return null;
  }
}

/** Sets the display zone; an unknown name keeps UTC. */
export function setZone(z: Zone) {
  const next = canonicalZone(z) ?? "UTC";
  const changed = next !== zone;
  zone = next;
  formatters.clear();
  offsets.clear();
  labels.clear();
  if (changed) for (const l of zoneListeners) l(zone);
}

const zoneListeners = new Set<(z: Zone) => void>();
/** Called after every change of the display zone; returns the unsubscribe function. */
export function onZoneChange(listener: (z: Zone) => void): () => void {
  zoneListeners.add(listener);
  return () => zoneListeners.delete(listener);
}

/** Common zones first, then the zone of this computer, then every zone `Intl` knows. */
const COMMON_ZONES = ["UTC", "Europe/Zurich", "Europe/Berlin", "Europe/Vienna", "Europe/Rome", "Europe/Paris", "Europe/London"];
export function zoneList(): Zone[] {
  const own = (() => {
    try {
      return Intl.DateTimeFormat().resolvedOptions().timeZone;
    } catch {
      return "UTC";
    }
  })();
  const all = (() => {
    try {
      return (Intl as unknown as { supportedValuesOf?: (k: string) => string[] }).supportedValuesOf?.("timeZone") ?? [];
    } catch {
      return [];
    }
  })();
  return Array.from(new Set([...COMMON_ZONES, own, ...all].filter(Boolean)));
}

/** Name of the display zone for headers and notes: "UTC" or the IANA name ("Europe/Zurich"). */
export function zoneName(): string {
  return zone;
}

const formatters = new Map<string, Intl.DateTimeFormat>();
function fmt(key: string, opts: Intl.DateTimeFormatOptions, locale = "de-CH") {
  const k = `${zone}|${key}`;
  let f = formatters.get(k);
  if (!f) {
    f = new Intl.DateTimeFormat(locale, { timeZone: zone, ...opts });
    formatters.set(k, f);
  }
  return f;
}

/** Calendar parts via `Intl` (any zone, any year). */
function intlParts(safe: number) {
  const p = fmt("parts", { year: "numeric", month: "2-digit", day: "2-digit", hour: "2-digit", minute: "2-digit", second: "2-digit", hour12: false }).formatToParts(new Date(safe));
  const get = (t: string) => p.find((x) => x.type === t)?.value ?? "";
  return { y: get("year"), m: get("month"), d: get("day"), h: get("hour") === "24" ? "00" : get("hour"), mi: get("minute"), s: get("second") };
}

const HOUR = 3_600_000;
const DAY = 24 * HOUR;
/** Offset of the display zone per UTC day (key -1 - day) and, on days with a change, per UTC hour
 *  (key = hour; null: the offset changes within that span). */
const offsets = new Map<number, number | null>();

function intlOffset(ms: number): number {
  const p = intlParts(ms);
  return Date.UTC(Number(p.y), Number(p.m) - 1, Number(p.d), Number(p.h), Number(p.mi), Number(p.s)) - Math.floor(ms / 1000) * 1000;
}

/** Offset over `[start, start + span)` if it is the same at both ends, else null. Offsets change
 *  at most twice a year (daylight saving), so equal ends mean a constant offset in between. */
function spanOffset(start: number, span: number): number | null {
  const a = intlOffset(start);
  return a === intlOffset(start + span - 1000) ? a : null;
}

/** Offset of the display zone at `ms` from a per-day cache, per hour on days with a change.
 *  Daylight saving changes fall on full UTC hours; an hour in which the offset does change
 *  (historical local mean time) gives null. */
function zoneOffset(ms: number): number | null {
  if (zone === "UTC") return 0;
  const day = Math.floor(ms / DAY);
  let off = offsets.get(-1 - day);
  if (off === undefined) {
    off = spanOffset(day * DAY, DAY);
    if (offsets.size > 50_000) offsets.clear();
    offsets.set(-1 - day, off);
  }
  if (off !== null) return off;
  const hour = Math.floor(ms / HOUR);
  let h = offsets.get(hour);
  if (h === undefined) {
    h = spanOffset(hour * HOUR, HOUR);
    offsets.set(hour, h);
  }
  return h;
}

const pad2 = (n: number) => (n < 10 ? `0${n}` : String(n));

function parts(ms: number) {
  // Clamp nonsensical timestamps (corrupt data) to the range of `Date`: `Intl`
  // would otherwise throw a RangeError and the whole view would fail.
  const safe = Number.isFinite(ms) ? Math.max(-MAX_DATE_MS, Math.min(MAX_DATE_MS, ms)) : 0;
  // Fast path (tables format thousands of times per scroll; `formatToParts` costs several µs
  // each): the UTC fields of the shifted time. Same result as `Intl` for four-digit years.
  const off = zoneOffset(safe);
  if (off !== null) {
    const d = new Date(safe + off);
    const y = d.getUTCFullYear();
    if (y >= 1000 && y <= 9999)
      return { y: String(y), m: pad2(d.getUTCMonth() + 1), d: pad2(d.getUTCDate()), h: pad2(d.getUTCHours()), mi: pad2(d.getUTCMinutes()), s: pad2(d.getUTCSeconds()) };
  }
  return intlParts(safe);
}

/** Short zone name per UTC day (days with a constant offset only), in the UI language. */
const labels = new Map<number, string>();
let labelsLocale = "";

/** Short name of the display zone at `ms` as `Intl` gives it in the UI language ("CET", "MESZ",
 *  "GMT-3", "JST"). Cached per UTC day: tables format thousands of times per scroll. */
export function zoneLabel(ms: number): string {
  if (zone === "UTC") return "UTC";
  const safe = Number.isFinite(ms) ? Math.max(-MAX_DATE_MS, Math.min(MAX_DATE_MS, ms)) : 0;
  const loc = locale();
  if (loc !== labelsLocale) {
    labels.clear();
    labelsLocale = loc;
  }
  zoneOffset(safe);
  const day = Math.floor(safe / DAY);
  // Only a day with one offset has one name (a name changes with the offset).
  const constant = offsets.get(-1 - day) !== null;
  if (constant) {
    const hit = labels.get(day);
    if (hit !== undefined) return hit;
  }
  let name = zone;
  try {
    name = fmt(`zone|${loc}`, { timeZoneName: "short" }, loc).formatToParts(new Date(safe)).find((p) => p.type === "timeZoneName")?.value || zone;
  } catch {
    // keep the IANA name
  }
  if (constant) {
    if (labels.size > 50_000) labels.clear();
    labels.set(day, name);
  }
  return name;
}

const MAX_DATE_MS = 8.64e15;

/** Point in time as in the table: "17.06.2026 16:00:21 UTC". */
export function formatTime(ms: number | null | undefined): string {
  if (ms === null || ms === undefined || !Number.isFinite(ms)) return "–";
  // Outside the range of `Date` (±8.64e15 ms) `Intl` would throw a RangeError; the value
  // (e.g. a nonsensical timestamp from a file system) stays visible as a number.
  if (Math.abs(ms) > MAX_DATE_MS) return `${ms} ms`;
  const p = parts(ms);
  return `${p.d}.${p.m}.${p.y} ${p.h}:${p.mi}:${p.s} ${zoneLabel(ms)}`;
}

/** A local wall-clock time without zone (ADR 0088: FAT, exFAT, classic HFS), kept as if it were
 *  UTC: in the layout of [`formatTime`], but never converted to the display zone; `mark` stands
 *  where the zone would ("17.06.2026 16:00:21 local"). */
export function formatWallClock(ms: number | null | undefined, mark = ""): string {
  if (ms === null || ms === undefined || !Number.isFinite(ms)) return "–";
  if (Math.abs(ms) > MAX_DATE_MS) return `${ms} ms`;
  const d = new Date(ms);
  const s = `${pad2(d.getUTCDate())}.${pad2(d.getUTCMonth() + 1)}.${String(d.getUTCFullYear()).padStart(4, "0")} ${pad2(d.getUTCHours())}:${pad2(d.getUTCMinutes())}:${pad2(d.getUTCSeconds())}`;
  return mark ? `${s} ${mark}` : s;
}

/** ISO text from the case file (`2026-10-20T14:03:12.123Z`) → display. */
export function formatIso(v: unknown): string {
  if (typeof v !== "string") return v === null || v === undefined ? "–" : String(v);
  const ms = Date.parse(v);
  return Number.isFinite(ms) ? formatTime(ms) : v;
}

const MONTHS: Partial<Record<Lang, string[]>> = {
  de: ["Jan", "Feb", "Mär", "Apr", "Mai", "Jun", "Jul", "Aug", "Sep", "Okt", "Nov", "Dez"],
  en: ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"],
  fr: ["janv", "févr", "mars", "avr", "mai", "juin", "juil", "août", "sept", "oct", "nov", "déc"],
  it: ["gen", "feb", "mar", "apr", "mag", "giu", "lug", "ago", "set", "ott", "nov", "dic"],
  es: ["ene", "feb", "mar", "abr", "may", "jun", "jul", "ago", "sep", "oct", "nov", "dic"]
};

let monthsCache: { locale: string; names: string[] } | null = null;

/** Short month names from `Intl` for languages without a hand-made list. */
function intlMonths(): string[] {
  const loc = locale();
  if (monthsCache?.locale !== loc) {
    const f = new Intl.DateTimeFormat(loc, { month: "short", timeZone: "UTC" });
    monthsCache = { locale: loc, names: Array.from({ length: 12 }, (_, i) => f.format(Date.UTC(2024, i, 15))) };
  }
  return monthsCache.names;
}

/** "16 Mar" (short month abbreviation in the display language, as in the timeline). */
export function formatDayMonth(ms: number): string {
  const p = parts(ms);
  const lang = getLang();
  const month = (MONTHS[lang] ?? intlMonths())[Number(p.m) - 1];
  return lang === "de" ? `${Number(p.d)}. ${month}` : `${Number(p.d)} ${month}`;
}

/** Day with weekday in the display language and zone, e.g. "Saturday, 20 December 2025" (chat history). */
export function formatDayLong(ms: number): string {
  const safe = Number.isFinite(ms) ? Math.max(-MAX_DATE_MS, Math.min(MAX_DATE_MS, ms)) : 0;
  // Cached formatter: building an `Intl.DateTimeFormat` costs about a millisecond, and a chat
  // history asks for one day label per message.
  const loc = locale();
  return fmt(`dayLong|${loc}`, { weekday: "long", day: "numeric", month: "long", year: "numeric" }, loc).format(new Date(safe));
}

/** Time of day only: "16:00:21" (the day stands in a separator above). */
export function formatClock(ms: number | null | undefined): string {
  if (ms === null || ms === undefined || !Number.isFinite(ms) || Math.abs(ms) > MAX_DATE_MS) return "–";
  const p = parts(ms);
  return `${p.h}:${p.mi}:${p.s}`;
}

/** Days between the calendar days of `a` and `b` in the display zone (b − a). */
function dayDiff(a: number, b: number): number {
  const p = parts(a);
  const q = parts(b);
  return Math.round((Date.UTC(Number(q.y), Number(q.m) - 1, Number(q.d)) - Date.UTC(Number(p.y), Number(p.m) - 1, Number(p.d))) / DAY);
}

/** Calendar date in the UI language and the display zone ("18 Nov 2026", "18.11.2026"). */
function intlDate(ms: number, opts: Intl.DateTimeFormatOptions): string {
  const loc = locale();
  return fmt(`intl|${loc}|${JSON.stringify(opts)}`, opts, loc).format(new Date(ms));
}

/** When something happened, for lists of cases and runs (FLOW, ADR 0062 addendum): "today 14:05 UTC",
 *  "yesterday", otherwise the date in the UI language; always in the display zone (as in FLOW
 *  Explore), never in the computer's local time without a zone. */
export function formatWhen(ms: number | null | undefined, now = Date.now()): string {
  if (ms === null || ms === undefined || !Number.isFinite(ms) || Math.abs(ms) > MAX_DATE_MS) return "–";
  const diff = dayDiff(ms, now);
  if (diff === 0) {
    const p = parts(ms);
    return t("today {time}", { time: `${p.h}:${p.mi} ${zoneLabel(ms)}` });
  }
  if (diff === 1) return t("yesterday");
  return intlDate(ms, { day: "numeric", month: "short", year: "numeric" });
}

/** A time of day with its zone today ("14:05 UTC"), on another day with the date in the UI
 *  language ("18 Nov, 14:05 UTC"); in the display zone. */
export function formatShortTime(ms: number | null | undefined, now = Date.now()): string {
  if (ms === null || ms === undefined || !Number.isFinite(ms) || Math.abs(ms) > MAX_DATE_MS) return "–";
  const p = parts(ms);
  const time = `${p.h}:${p.mi} ${zoneLabel(ms)}`;
  return dayDiff(ms, now) === 0 ? time : `${intlDate(ms, { day: "numeric", month: "short" })}, ${time}`;
}

export function formatDate(ms: number): string {
  const p = parts(ms);
  return `${p.d}.${p.m}.${p.y}`;
}

/** Calendar parts in the display zone (for axis labels). */
export function calendar(ms: number) {
  const p = parts(ms);
  return { y: Number(p.y), m: Number(p.m), d: Number(p.d), h: Number(p.h) };
}

/** Offset of the display zone from UTC in ms at time `ms`. */
function offsetAt(ms: number): number {
  if (zone === "UTC") return 0;
  const p = parts(ms);
  return Date.UTC(Number(p.y), Number(p.m) - 1, Number(p.d), Number(p.h), Number(p.mi), Number(p.s)) - Math.floor(ms / 1000) * 1000;
}

/** Wall-clock time in the display zone → UTC milliseconds. */
export function zonedToUtc(y: number, m: number, d: number, h = 0): number {
  const local = Date.UTC(y, m - 1, d, h);
  const first = local - offsetAt(local);
  return local - offsetAt(first);
}

/** "DD.MM.YYYY", "MM.YYYY", "YYYY", ISO "YYYY-MM-DD" and "YYYY-MM" → half-open range in the display zone.
 *  A date that does not exist (31.02., month 13) gives null instead of rolling over into the next month. */
export function localRange(input: string): [number, number] | null {
  const days = (y: number, m: number) => new Date(Date.UTC(y, m, 0)).getUTCDate();
  const ok = (y: number, m?: number, d?: number) =>
    y >= 1000 && y <= 9999 && (m === undefined || (m >= 1 && m <= 12)) && (d === undefined || (m !== undefined && d >= 1 && d <= days(y, m)));
  const iso = /^(\d{4})-(\d{1,2})(?:-(\d{1,2}))?$/.exec(input.trim());
  if (iso) {
    const [y, m] = [Number(iso[1]), Number(iso[2])];
    if (iso[3] === undefined) return ok(y, m) ? [zonedToUtc(y, m, 1), zonedToUtc(y, m + 1, 1)] : null;
    const d = Number(iso[3]);
    return ok(y, m, d) ? [zonedToUtc(y, m, d), zonedToUtc(y, m, d + 1)] : null;
  }
  const nums = input.trim().split(".").map((s) => s.trim());
  if (nums.some((n) => !/^\d+$/.test(n))) return null;
  const v = nums.map(Number);
  if (v.length === 3) return ok(v[2], v[1], v[0]) ? [zonedToUtc(v[2], v[1], v[0]), zonedToUtc(v[2], v[1], v[0] + 1)] : null;
  if (v.length === 2) return ok(v[1], v[0]) ? [zonedToUtc(v[1], v[0], 1), zonedToUtc(v[1], v[0] + 1, 1)] : null;
  if (v.length === 1 && nums[0].length === 4 && ok(v[0])) return [zonedToUtc(v[0], 1, 1), zonedToUtc(v[0] + 1, 1, 1)];
  return null;
}

/** Column filter for time columns: date or range "a - b" → `@from..to` (ms), otherwise null. A range
 *  already in that form ("Open in data" of one record) is taken as it is. */
export function dateFilter(text: string): string | null {
  const raw = rawRange(text);
  if (raw) return raw;
  const bounds = text.split(/\s+[-–]\s+|\s*–\s*/).map((s) => s.trim()).filter(Boolean);
  if (bounds.length === 1) {
    const r = localRange(bounds[0]);
    return r ? `@${r[0]}..${r[1]}` : null;
  }
  if (bounds.length === 2) {
    const a = localRange(bounds[0]);
    const b = localRange(bounds[1]);
    return a && b ? `@${a[0]}..${b[1]}` : null;
  }
  return null;
}

/** ISO time (UTC) for exports; outside the range of `Date` or invalid: "". */
export function isoTime(ms: number | null | undefined): string {
  if (ms === null || ms === undefined || !Number.isFinite(ms) || Math.abs(ms) > MAX_DATE_MS) return "";
  return new Date(ms).toISOString();
}

/** Thousands separator as in the app: 2’018’604. */
/** Elapsed or remaining time in seconds as "m:ss", from an hour on "h:mm:ss" (whole seconds). */
export function formatElapsed(seconds: number): string {
  const total = Math.max(0, Math.floor(Number.isFinite(seconds) ? seconds : 0));
  const h = Math.floor(total / 3600);
  const m = Math.floor((total % 3600) / 60);
  const pad = (n: number) => String(n).padStart(2, "0");
  return h > 0 ? `${h}:${pad(m)}:${pad(total % 60)}` : `${m}:${pad(total % 60)}`;
}

export function formatCount(n: number): string {
  if (typeof n !== "number" || !Number.isFinite(n)) return "–";
  return Math.round(n)
    .toString()
    .replace(/\B(?=(\d{3})+(?!\d))/g, "’");
}

export function formatBytes(n: number | null | undefined): string {
  if (n === null || n === undefined || typeof n !== "number" || !Number.isFinite(n)) return "–";
  if (n < 1024) return `${n} B`;
  const units = ["KB", "MB", "GB", "TB"];
  let v = n / 1024;
  let i = 0;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i += 1;
  }
  return `${v.toFixed(v < 10 ? 1 : 0)} ${units[i]}`;
}

/** Size for provenance (media, source file): the rounded size and the exact byte count,
 *  e.g. "2.1 KB (2’107 bytes)"; below 1 KB the byte count alone. */
export function formatBytesExact(n: number | null | undefined): string {
  if (n === null || n === undefined || typeof n !== "number" || !Number.isFinite(n) || n < 1024) return formatBytes(n);
  return `${formatBytes(n)} (${t("{n} bytes", { n: formatCount(n) })})`;
}

/** Wall-clock text of a local time without zone (seconds, kept as if UTC; ADR 0088): not
 *  converted to the display zone, since the true offset is unknown. */
export function wallClock(v: number): string {
  try {
    return new Date(v * 1000).toISOString().replace("T", " ").replace(/(\.000)?Z$/, "");
  } catch {
    return String(v);
  }
}

/** A record's primary time (ms) for display. If its field (`field`, the description's primary
 *  time, or `tsField` when the time fell back to another field, schema 12) is local wall-clock
 *  time without zone (`localTimes`, ADR 0088), it is shown as stored and marked "local" instead
 *  of being converted with a zone. */
export function recordTime(r: { ts: number | null; localTimes?: string[]; tsField?: string }, field?: string | null): string {
  if (r.ts === null || r.ts === undefined) return "–";
  const f = r.tsField ?? field;
  return f && r.localTimes?.includes(f) ? formatWallClock(r.ts, t("local")) : formatTime(r.ts);
}

/** Like [`formatTime`] with the milliseconds (`12:03:04.120`), for file-system times that keep
 *  sub-second precision (schema 12). */
export function formatTimeMs(ms: number | null | undefined): string {
  const s = formatTime(ms);
  if (ms === null || ms === undefined || !Number.isFinite(ms) || Math.abs(ms) > MAX_DATE_MS) return s;
  const frac = String(((ms % 1000) + 1000) % 1000).padStart(3, "0");
  return s.replace(/(\d\d:\d\d:\d\d)/, `$1.${frac}`);
}

export function shortHash(h: string | null | undefined, n = 12): string {
  if (typeof h !== "string") return h === null || h === undefined ? "–" : String(h);
  return h ? (h.length > n ? `${h.slice(0, n)}…` : h) : "–";
}
