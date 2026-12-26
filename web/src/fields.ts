// What the fields of a record say regardless of display and language: durations and names. Used by
// the tables and by the CSV of the HTML export (adapter/sql.ts). No dependencies
// (scripts/adapter-check.ts); the server has the same rules in crates/flown6-view/src/api/csv.rs.

export type Data = Record<string, unknown>;

export const text = (v: unknown): string => (v === null || v === undefined ? "" : typeof v === "string" ? v.trim() : typeof v === "number" || typeof v === "boolean" ? String(v) : "");
/** First non-empty value among the named fields. */
export const first = (data: Data, names: string[]): string => {
  for (const n of names) {
    const s = text(data[n]);
    if (s) return s;
  }
  return "";
};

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

/** Milliseconds of a stored time; without a zone read as UTC, so that a span does not depend on
 *  the time zone of the computer. */
function isoMs(v: unknown): number | null {
  if (typeof v !== "string") return null;
  const m = /^(\d{4}-\d\d-\d\d)[T ](\d\d:\d\d(?::\d\d(?:\.\d+)?)?)(Z|[+-]\d\d:\d\d)?$/i.exec(v.trim());
  const ms = m ? Date.parse(`${m[1]}T${m[2]}${m[3] ?? "Z"}`) : NaN;
  return Number.isFinite(ms) ? ms : null;
}

/** Duration in seconds: a duration field, otherwise end − start. */
export function durationOf(data: Data): number | null {
  for (const [k, v] of Object.entries(data)) {
    const d = durationField(k, v);
    if (d !== null) return d;
  }
  for (const [a, b] of [["start", "end"], ["entry", "exit"], ["time_start", "time_end"]] as const) {
    const s = isoMs(data[a]);
    const e = isoMs(data[b]);
    if (s !== null && e !== null && e >= s) return (e - s) / 1000;
  }
  return null;
}

const CONTACT_NAME = ["display_name", "name", "full_name", "nickname", "username", "user_name", "handle", "organization", "title"];
export function contactName(data: Data): string {
  const full = [first(data, ["first_name", "given_name"]), first(data, ["last_name", "family_name"])].filter(Boolean).join(" ");
  return full || first(data, CONTACT_NAME);
}
