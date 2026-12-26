// Presentation per kind of record (calls, contacts, e-mail, web, places, app usage, calendar):
// which columns a table gets when a selection holds only one kind, and what stands at the top of
// the detail area. The fields of the many descriptions of a kind are named alike, not identically;
// each role therefore lists the field names that carry it. A description without such a field
// leaves the cell empty — nothing is derived that the source does not say.

import type { ReactNode } from "react";
import type { ArtifactRow, CaseMeta, DescriptionInfo } from "./adapter";
import { contactName, durationField, durationOf, first, text, type Data } from "./fields";
import { formatBytes, formatTime, recordTime } from "./format";
import { t } from "./i18n";
import { callDirection, callOutcome, type CallOutcome, type Direction } from "./calls";
import { appOf, descriptionsFor, genericColumns, navKind, PATH_COLUMN, type Column, type CsvColumn, type Nav } from "./model";
import { cleanMarkup, formatDuration, hostOf, readableLabel, searchTermOf } from "./readable";
import { summary } from "./summary";
import { PlayButton } from "./components/Media";
import { Hl } from "./components/Highlight";
import { displaySummary } from "./model";

/** Name of the field `first` takes its value from; null when none has one. */
const keyOf = (data: Data, names: string[]): string | null => names.find((n) => text(data[n])) ?? null;
/** Name of the field `num` takes its value from. */
const numKeyOf = (data: Data, names: string[]): string | null => names.find((n) => typeof data[n] === "number") ?? null;
const named = (...keys: Array<string | null>): string[] => keys.filter((k): k is string => k !== null);
const num = (data: Data, names: string[]): number | null => {
  for (const n of names) if (typeof data[n] === "number") return data[n] as number;
  return null;
};
const time = (data: Data, names: string[]): number | null => {
  for (const n of names) {
    const v = data[n];
    const ms = typeof v === "string" ? Date.parse(v) : NaN;
    if (Number.isFinite(ms)) return ms;
  }
  return null;
};

// ------------------------------------------------------------------ roles

/** Direction and outcome of a call in words, e.g. "Outgoing · Missed"; "–" when the source says neither. */
export function callLabel(direction: Direction, outcome: CallOutcome | null): string {
  const dir = direction === "incoming" ? t("Incoming") : direction === "outgoing" ? t("Outgoing") : "";
  const end = outcome === "missed" ? t("Missed") : outcome === "rejected" ? t("Rejected") : "";
  return [dir, end].filter(Boolean).join(" · ") || "–";
}

// The other party of a call as the descriptions name it (phone number, account, JID); the first one with a value counts.
const NUMBER = ["address", "number", "phone", "phone_number", "formatted_number", "raw_number", "remote_party", "partner_jid", "remote_user_id", "remote_user", "original_number", "participant", "contact", "callee", "target", "sender", "host", "handle"];
const PERSON = ["contact_name", "participant_name", "party_name", "target_name", "display_name", "name", "participants"];
const PHONES = ["phone", "phones", "phone_number", "number", "phone_numbers"];
const CONTACT_MAILS = ["email", "emails", "email_address", "email_addresses", "mail"];
const CONTACT_ACCOUNTS = ["jid", "username", "user_name", "handle", "account", "skypename"];
const MAIL_FROM = ["from_address", "sender", "from", "from_name"];
const SEARCH_TERM = ["term", "query", "normalized_term", "keyword", "source_text", "destination", "place"];
const TITLE = ["title", "name", "subject", "places_title", "custom_title"];
const ACCURACY = ["horizontal_accuracy", "uncertainty", "horizontal_uncertainty", "accuracy_m", "location_accuracy", "accuracy"];
const APP_ID = ["bundle_id", "package", "app", "source_bundle_id", "identifier"];

/** "47.37655, 9.32590" (five decimals ≈ 1 m); empty without coordinates. */
export function coordinates(data: Data): string {
  const lat = num(data, ["latitude", "lat"]);
  const lon = num(data, ["longitude", "lon", "lng"]);
  return lat === null || lon === null ? "" : `${lat.toFixed(5)}, ${lon.toFixed(5)}`;
}
const accuracy = (data: Data): string => {
  const a = num(data, ACCURACY);
  if (a === null || a < 0) return "";
  // From a kilometre on in kilometres: "± 149 km" instead of "± 149000 m".
  return a >= 1000 ? `± ${a >= 10_000 ? Math.round(a / 1000) : (a / 1000).toFixed(1)} km` : `± ${a < 10 ? a.toFixed(1) : Math.round(a)} m`;
};
/** Coarser than 50 km: a tower or region entry, no position of the device — shown dimmed. */
const coarse = (data: Data) => (num(data, ACCURACY) ?? 0) >= 50_000;

/** All-day entry: starts at midnight and ends at the last second of a day (in UTC, as stored). */
function allDay(data: Data): boolean {
  const s = time(data, ["start"]);
  const e = time(data, ["end"]);
  if (s === null || e === null) return false;
  const day = 86_400_000;
  return s % day === 0 && ((e + 1000) % day === 0 || e % day === 0) && e > s;
}

const names = new WeakMap<CaseMeta, Map<string, string>>();
/** Name of an app by its identifier, as far as a description of the catalog names it. */
export function appName(meta: CaseMeta, id: string): string {
  let m = names.get(meta);
  if (!m) {
    m = new Map();
    for (const d of meta.descriptions) if (d.app?.package && d.app.name && !m.has(d.app.package)) m.set(d.app.package, d.app.name);
    names.set(meta, m);
  }
  return m.get(id) ?? "";
}

/** "Biome: App in foreground" → source "Biome", event "App in foreground". */
function titleParts(d: DescriptionInfo | undefined): { source: string; event: string } {
  const title = d?.title ?? "";
  const i = title.indexOf(": ");
  return i > 0 ? { source: title.slice(0, i), event: title.slice(i + 2) } : { source: d ? appOf(d).label : "", event: title };
}

// ------------------------------------------------------------------ columns

type Ctx = { meta: CaseMeta; desc: (r: ArtifactRow) => DescriptionInfo | undefined };
const TS: Column = {
  key: "ts",
  get label() {
    return t("Time");
  },
  width: 172,
  kind: "timestamp",
  date: true,
  value: (r) => recordTime(r)
};
/** Column put together from several fields: shown, not sortable or filterable. */
const col = (key: string, label: string, width: number, value: (r: ArtifactRow) => string, more: Partial<Column> = {}): Column => ({ key: `p.${key}`, label, width, display: true, value, ...more });
/**
 * Column over the first non-empty of several fields (`c.<f1>|<f2>`): the server knows the same
 * expression, so the column can be filtered and sorted, and its values offered as a choice.
 */
const fcol = (fields: string[], label: string, width: number, more: Partial<Column> = {}): Column => ({ key: `c.${fields.join("|")}`, label, width, value: (r) => first(r.data, fields), ...more });
// CSV export of the columns put together here: the stored values they come from, not the display
// form (sizes in bytes, no rounding, no words of the display language).
/** CSV column: first non-empty of several fields. */
const raw = (label: string, ...fields: string[]): CsvColumn => ({ key: `c.${fields.join("|")}`, label });
/** One CSV column per field, named after it. */
const each = (...fields: string[]): CsvColumn[] => fields.map((f) => raw(readableLabel(f), f));
const csvDuration = (label: string): CsvColumn[] => [{ key: "p.duration", label: `${label} (s)` }];
const dim = (main: string, extra: string): ReactNode =>
  main || extra ? (
    <>
      {main}
      {main && extra ? " " : ""}
      {extra ? <span className="cell-dim">{extra}</span> : null}
    </>
  ) : null;
const mark = (s: string): ReactNode => (s ? <span className="cell-mark">{s}</span> : null);
const duration = (r: ArtifactRow) => {
  const d = durationOf(r.data);
  return d === null ? "" : formatDuration(d);
};
const source = (c: Ctx) => col("source", t("Source"), 130, (r) => titleParts(c.desc(r)).source, { render: (r) => mark(titleParts(c.desc(r)).source) });
const website = () => col("website", t("Website"), 180, (r) => hostOf(first(r.data, ["url", "host", "domain"])) || first(r.data, ["host", "domain"]), { csv: [raw("URL", "url"), raw(t("Website"), "host", "domain")], kind: "primary" });

/** Record of a mail store without a subject (message file, mailbox entry): what names it instead. */
const mailFallback = (r: ArtifactRow) => first(r.data, ["file_name", "mailbox", "folder"]) || r.path.split("/").pop() || "";

const KINDS: Record<string, (c: Ctx) => Column[]> = {
  calls: (c) => [
    TS,
    col("direction", t("Direction"), 170, (r) => callLabel(callDirection(r.data), callOutcome(r.data)), { csv: [{ key: "p.callDirection", label: t("Direction") }],
      render: (r) => {
        const d = callDirection(r.data);
        const o = callOutcome(r.data);
        return <span className={`cell-direction cell-direction--${o ?? d}`}>{callLabel(d, o)}</span>;
      }
    }),
    col("counterpart", t("Counterpart"), 260, (r) => [first(r.data, PERSON), first(r.data, NUMBER)].filter(Boolean).join(" · "), { csv: [raw(t("Counterpart"), ...PERSON), raw(t("Identifier"), ...NUMBER)], kind: "primary", render: (r) => dim(first(r.data, PERSON) || first(r.data, NUMBER), first(r.data, PERSON) ? first(r.data, NUMBER) : "") }),
    col("duration", t("Duration"), 110, duration, { csv: csvDuration(t("Duration")), className: "table-cell--num" }),
    col("service", t("Service"), 150, (r) => appName(c.meta, first(r.data, ["service_provider"])) || (c.desc(r) ? appOf(c.desc(r)!).label : ""), { csv: [raw(t("Service"), "service_provider")] })
  ],
  contacts: (c) => [
    col("name", t("Name"), 220, (r) => contactName(r.data), { csv: [{ key: "p.contactName", label: t("Name") }], kind: "primary" }),
    col("phone", t("Phone"), 240, (r) => cleanMarkup(first(r.data, PHONES)), { csv: [raw(t("Phone"), ...PHONES)] }),
    fcol(["organization", "organisation", "company"], t("Organisation"), 170),
    col("source", t("Source"), 130, (r) => (c.desc(r) ? appOf(c.desc(r)!).label : ""), { render: (r) => mark(c.desc(r) ? appOf(c.desc(r)!).label : "") }),
    { ...TS, label: t("Changed") }
  ],
  email: (c) => [
    TS,
    fcol(MAIL_FROM, t("From"), 220, { kind: "primary" }),
    col("subject", t("Subject"), 380, (r) => first(r.data, ["subject"]) || mailFallback(r), { csv: [raw(t("Subject"), "subject")], kind: "text", render: (r) => (first(r.data, ["subject"]) ? first(r.data, ["subject"]) : dim("", mailFallback(r))) }),
    source(c)
  ],
  browser_history: (c) => [TS, col("title", t("Title"), 380, (r) => first(r.data, TITLE) || first(r.data, ["url"]), { csv: [raw(t("Title"), ...TITLE)], kind: "text" }), website(), source(c)],
  browser_bookmarks: (c) => [TS, col("title", t("Title"), 380, (r) => first(r.data, TITLE) || first(r.data, ["url"]), { csv: [raw(t("Title"), ...TITLE)], kind: "text" }), website(), source(c)],
  searches: (c) => [
    TS,
    col("term", t("Search term"), 380, (r) => first(r.data, SEARCH_TERM) || searchTermOf(first(r.data, ["url"]))?.term || first(r.data, ["title"]), { csv: [raw(t("Search term"), ...SEARCH_TERM)], kind: "primary" }),
    website(),
    source(c)
  ],
  calendar: () => [
    { ...TS, label: t("Start") },
    fcol(TITLE, t("Title"), 320, { kind: "primary" }),
    col("duration", t("Duration"), 120, (r) => (allDay(r.data) ? t("all-day") : duration(r)), { csv: csvDuration(t("Duration")), render: (r) => (allDay(r.data) ? mark(t("all-day")) : duration(r)) }),
    fcol(["calendar", "calendar_name", "list", "list_name"], t("Calendar"), 200),
    fcol(["account", "account_name"], t("Account"), 170)
  ],
  app_usage: (c) => [
    TS,
    col("app", t("App"), 320, (r) => [appName(c.meta, first(r.data, APP_ID)), first(r.data, APP_ID)].filter(Boolean).join(" · "), { csv: [raw(t("App"), ...APP_ID)], kind: "primary", render: (r) => {
      const id = first(r.data, APP_ID);
      const name = appName(c.meta, id);
      return dim(name || id, name ? id : "");
    } }),
    col("event", t("Event"), 220, (r) => titleParts(c.desc(r)).event),
    col("duration", t("Duration"), 110, duration, { csv: csvDuration(t("Duration")), className: "table-cell--num" }),
    source(c)
  ]
};
// ---- Windows: event log, logons, program runs (codes that Windows itself defines) ----

/** Level of a Windows event (1–5), as Windows names it; other values stay numbers. */
export function eventLevel(v: unknown): { text: string; tone: "error" | "warning" | "" } | null {
  switch (v) {
    case 1:
      return { text: t("Critical"), tone: "error" };
    case 2:
      return { text: t("Error"), tone: "error" };
    case 3:
      return { text: t("Warning"), tone: "warning" };
    case 4:
      return { text: t("Information"), tone: "" };
    case 5:
      return { text: t("Verbose"), tone: "" };
    default:
      return null;
  }
}

/** Logon type of the Windows security log (2 interactive, 3 network …); unknown values stay numbers. */
export function logonType(v: unknown): string {
  switch (v) {
    case 2:
      return t("interactive");
    case 3:
      return t("network");
    case 4:
      return t("batch");
    case 5:
      return t("service");
    case 7:
      return t("unlock");
    case 8:
      return t("network (clear text)");
    case 9:
      return t("new credentials");
    case 10:
      return t("remote desktop");
    case 11:
      return t("cached credentials");
    default:
      return typeof v === "number" ? String(v) : "";
  }
}

/** What an event of the Windows security log is, by its id; null for ids not listed here. */
export function accountAction(v: unknown): { text: string; alert?: boolean } | null {
  switch (v) {
    case 4624:
      return { text: t("Logon") };
    case 4625:
      return { text: t("Failed logon"), alert: true };
    case 4634:
    case 4647:
      return { text: t("Logoff") };
    case 4648:
      return { text: t("Logon with other credentials") };
    case 4672:
      return { text: t("Special privileges") };
    case 4720:
      return { text: t("Account created") };
    case 4726:
      return { text: t("Account deleted"), alert: true };
    case 4722:
      return { text: t("Account enabled") };
    case 4725:
      return { text: t("Account disabled") };
    case 4723:
    case 4724:
      return { text: t("Password changed") };
    case 4738:
      return { text: t("Account changed") };
    case 4740:
      return { text: t("Account locked out"), alert: true };
    case 4728:
    case 4732:
    case 4756:
      return { text: t("Added to group") };
    case 4729:
    case 4733:
    case 4757:
      return { text: t("Removed from group") };
    default:
      return null;
  }
}

const ACCOUNT = ["user", "username", "target", "email", "skypename", "account", "name"];
/** Accounts of the system itself (services, window manager, the machine account): shown dimmed. */
const systemAccount = (name: string) => /^(SYSTEM|LOCAL SERVICE|NETWORK SERVICE|LOKALER DIENST|NETZWERKDIENST|ANONYMOUS LOGON|DWM-\d+|UMFD-\d+)$/i.test(name) || name.endsWith("$");
const PROGRAM = ["executable", "program", "path"];
/** "Unknown" as a detected file type: runs write "unknown"; older cases wrote "unbekannt". */
const UNKNOWN = /^(unknown|unbekannt|inconnu|sconosciuto|desconocido)$/i;
/** Detected file type for display: every spelling of "unknown" (or none) → the translated word. */
const detectedType = (found: string) => (found && !UNKNOWN.test(found) ? found : t("unknown"));
const leaf = (p: string) => p.split(/[\\/]/).pop() ?? p;
/** "Prefetch (program execution)" → "Prefetch". */
const shortTitle = (d: DescriptionInfo | undefined) => (d?.title ?? "").replace(/\s*[(:].*$/, "");
const REACTIONS = [
  ["favorite_count", "likes", "favorites"],
  ["retweet_count", "retweets", "forwards_count"],
  ["reply_count", "replies", "comments_count"]
];
const POST_VIEWS = ["views", "view_count"];
const POST_TEXT = ["text", "body", "caption"];
const POST_NAME = ["author_name", "channel_name", "name"];
const POST_HANDLE = ["author_username", "username", "account"];
const reactions = (data: Data) => REACTIONS.map((names) => num(data, names));

/** Post of a social network to read: author, text and the counts the app stored. */
export function postOf(record: ArtifactRow, d: DescriptionInfo | undefined): { name: string; handle: string; text: string; counts: Array<[string, number]>; /** Fields the post block shows. */ fields: string[] } | null {
  if (d?.category !== "social") return null;
  const data = record.data as Data;
  const text = first(data, POST_TEXT);
  if (!text) return null;
  const [likes, shares, replies] = reactions(data);
  const counts: Array<[string, number]> = [];
  if (likes !== null) counts.push([t("Likes"), likes]);
  if (shares !== null) counts.push([t("Shares"), shares]);
  if (replies !== null) counts.push([t("Replies"), replies]);
  const views = num(data, POST_VIEWS);
  if (views !== null) counts.push([t("Views"), views]);
  const fields = named(keyOf(data, POST_TEXT), keyOf(data, POST_NAME), keyOf(data, POST_HANDLE), ...REACTIONS.map((names) => numKeyOf(data, names)), numKeyOf(data, POST_VIEWS));
  return { name: first(data, POST_NAME), handle: first(data, POST_HANDLE), text, counts, fields };
}

/** Data of a Windows event as name and value (line breaks of the source kept as such). */
export function eventDataOf(record: ArtifactRow, d: DescriptionInfo | undefined): Array<[string, string]> | null {
  const v = (record.data as Data).data;
  if (d?.category !== "logs" || !v || typeof v !== "object" || Array.isArray(v)) return null;
  const rows: Array<[string, string]> = [];
  for (const [k, raw] of Object.entries(v as Data)) {
    const s = typeof raw === "string" ? raw : JSON.stringify(raw);
    // PowerShell and others pack "Name=Value" lines into one value: one row each.
    const lines = s.split(/\r?\n/).map((l) => l.trim()).filter(Boolean);
    const pairs = lines.length > 1 && lines.every((l) => /^[\w .-]{1,40}=/.test(l));
    if (pairs) for (const l of lines) rows.push([l.slice(0, l.indexOf("=")), l.slice(l.indexOf("=") + 1)]);
    else rows.push([k, s]);
  }
  return rows.length ? rows : null;
}

KINDS.logs = (c) => [
  TS,
  fcol(["level"], t("Severity"), 130, {
    valueLabel: (v) => eventLevel(Number(v))?.text ?? v,
    render: (r) => {
      const l = eventLevel(r.data.level);
      return l ? <span className={l.tone ? `cell-mark cell-mark--${l.tone}` : "cell-mark"}>{l.text}</span> : text(r.data.level);
    }
  }),
  fcol(["event_id", "status", "bugcheck_code"], "ID", 90, { className: "table-cell--num" }),
  col("provider", t("Provider"), 240, (r) => first(r.data, ["provider", "program", "channel", "client_ip"]) || shortTitle(c.desc(r)), { csv: [raw(t("Provider"), "provider", "program", "channel", "client_ip")], kind: "primary" }),
  col("event", t("Event"), 380, (r) => first(r.data, ["threat", "decoded", "bugcheck_name", "exception_name", "reason", "url", "path", "channel"]) || (c.desc(r)?.title ?? ""), { csv: [raw(t("Event"), "threat", "decoded", "bugcheck_name", "exception_name", "reason", "url", "path", "channel")], kind: "text" })
];
KINDS.accounts = (c) => [
  TS,
  col("action", t("Action"), 170, (r) => accountAction(r.data.event_id)?.text ?? c.desc(r)?.title ?? "", {
    kind: "primary",
    render: (r) => {
      const a = accountAction(r.data.event_id);
      return a ? <span className={a.alert ? "cell-alert" : undefined}>{a.text}</span> : dim("", c.desc(r)?.title ?? "");
    }
  }),
  col("account", t("Account"), 250, (r) => [first(r.data, ACCOUNT), first(r.data, ["domain", "target_domain"])].filter(Boolean).join(" · "), { csv: [raw(t("Account"), ...ACCOUNT), raw(readableLabel("domain"), "domain", "target_domain")],
    render: (r) => {
      const name = first(r.data, ACCOUNT);
      const domain = first(r.data, ["domain", "target_domain"]);
      return systemAccount(name) ? dim("", [name, domain].filter(Boolean).join(" · ")) : dim(name, domain);
    }
  }),
  fcol(["logon_type"], t("Type"), 150, { valueLabel: (v) => logonType(Number(v)), render: (r) => logonType(r.data.logon_type) }),
  col("from", t("From"), 150, (r) => first(r.data, ["ip_address", "workstation", "host"]).replace(/^-$/, ""), { csv: [raw(t("From"), "ip_address", "workstation", "host")] }),
  fcol(["event_id"], "ID", 110, { className: "table-cell--num", valueLabel: (v) => (accountAction(Number(v)) ? `${v} · ${accountAction(Number(v))!.text}` : v) })
];
KINDS.extension_mismatch = () => [
  TS,
  col("file", t("File"), 300, (r) => first(r.data, ["name"]) || leaf(r.path), { csv: [{ key: "p.fileName", label: t("File") }], kind: "primary" }),
  col("finding", t("Extension → content"), 300, (r) => (first(r.data, ["original_filename"]) ? t("renamed from {name}", { name: first(r.data, ["original_filename"]) }) : `${first(r.data, ["extension"])} → ${detectedType(first(r.data, ["detected_type"]))}`), { csv: each("extension", "detected_type", "original_filename"),
    render: (r) => {
      const original = first(r.data, ["original_filename"]);
      if (original) return dim(t("renamed from {name}", { name: original }), "");
      const found = first(r.data, ["detected_type"]);
      // Content not recognised: nothing to compare the extension with — shown dimmed.
      return found && !UNKNOWN.test(found) ? (
        <>
          <code>{first(r.data, ["extension"])}</code> → <strong>{found}</strong>
        </>
      ) : (
        dim("", `${first(r.data, ["extension"])} → ${detectedType(found)}`)
      );
    }
  }),
  col("size", t("Size"), 100, (r) => (typeof r.data.size === "number" ? formatBytes(r.data.size) : ""), { csv: [raw(t("Size"), "size")], className: "table-cell--num" })
];
KINDS.social = (c) => [
  TS,
  col("author", t("Author"), 240, (r) => [first(r.data, ["author_name", "channel_name", "name"]), first(r.data, ["author_username", "username", "account"])].filter(Boolean).join(" · "), { csv: [raw(t("Author"), ...POST_NAME), raw(t("Account"), ...POST_HANDLE)],
    kind: "primary",
    render: (r) => {
      const handle = first(r.data, ["author_username", "username", "account"]);
      return dim(first(r.data, ["author_name", "channel_name", "name"]) || handle, first(r.data, ["author_name", "channel_name", "name"]) && handle ? `@${handle}` : "");
    }
  }),
  fcol(["text", "body", "caption", "bio"], t("Post"), 420, { kind: "text" }),
  col("reactions", t("Reactions"), 130, (r) => reactions(r.data).filter((n) => n !== null).join(" · "), { csv: REACTIONS.map((names, i) => raw([t("Likes"), t("Shares"), t("Replies")][i]!, ...names)), className: "table-cell--num" }),
  source(c)
];
// ---- further kinds: what the record is about first, values with their unit ----

const bytes = (data: Data, names: string[]) => {
  const n = num(data, names);
  return n === null || n < 0 ? "" : formatBytes(n);
};
const sum = (data: Data, names: string[]): number | null => {
  const vs = names.map((n) => data[n]).filter((v): v is number => typeof v === "number");
  return vs.length ? vs.reduce((a, b) => a + b, 0) : null;
};
/** `shutdown_requested` → "shutdown requested": words of the source made readable, not translated. */
const words = (s: string) => s.replace(/_/g, " ");
const appCell = (c: Ctx, r: ArtifactRow, name: string) => {
  const id = first(r.data, APP_ID);
  const shown = name || appName(c.meta, id);
  return dim(shown || id, shown && id && shown !== id ? id : "");
};
const NOTE_TEXT = ["body", "text", "content", "snippet"];
const DL_FILE = ["target_path", "current_path", "path", "destination", "title"];
/** State of a download from its byte counts (the state codes differ per browser). */
function downloadState(data: Data): string {
  const total = num(data, ["total_bytes", "file_size"]);
  const got = num(data, ["received_bytes"]);
  if (total === null || got === null || total <= 0) return "";
  return got >= total ? t("complete") : t("incomplete");
}
/** What is known about a stored password: never the password itself. */
function passwordState(data: Data): string {
  if (data.never_save === true) return t("never save");
  const n = num(data, ["password_bytes"]);
  return n !== null && n > 0 ? t("stored encrypted ({size})", { size: formatBytes(n) }) : "";
}
const HEALTH_VALUES = ["steps", "distance", "quantity", "average_heart_rate", "calories", "elevation_gain", "walking_speed_mps", "step_length_m"];
/** Measured value of a health record with the name of its field ("Steps 23"). */
function healthValue(data: Data): string {
  for (const n of HEALTH_VALUES) {
    const v = data[n];
    if (typeof v === "number") return `${Number.isInteger(v) ? v : v.toFixed(2)} ${words(n.replace(/_(mps|m|pct)$/, (u) => ({ _mps: " m/s", _m: " m", _pct: " %" })[u] ?? ""))}`;
  }
  return "";
}
function powerEvent(data: Data, d: DescriptionInfo | undefined): string {
  if (typeof data.plugged_in === "boolean") return data.plugged_in ? t("Charger connected") : t("Charger disconnected");
  return words(first(data, ["event", "state", "battery_status", "title"])) || titleParts(d).event;
}
/** Text to read in the detail area: a note or what was on the clipboard. */
export function textOf(record: ArtifactRow, d: DescriptionInfo | undefined): { text: string; hint: string; /** Field the text is read from. */ fields: string[] } | null {
  if (d?.category !== "notes" && d?.category !== "clipboard") return null;
  const names = d.category === "notes" ? NOTE_TEXT : ["text", "html_text", "uri"];
  const text = first(record.data as Data, names);
  if (!text) return null;
  // 12, 18 or 24 lower-case words: the shape of a wallet recovery phrase. A hint, not a finding.
  const ws = text.trim().split(/\s+/);
  const phrase = d.category === "clipboard" && [12, 18, 24].includes(ws.length) && ws.every((w) => /^[a-z]{3,8}$/.test(w));
  return { text, hint: phrase ? t("possibly a recovery phrase ({n} words)", { n: ws.length }) : "", fields: named(keyOf(record.data as Data, names)) };
}

KINDS.voicemail = () => [
  // The source stores the time as a raw value (seconds since 1970); shown as time, the raw value stays in the details.
  col("time", t("Time"), 172, (r) => formatTime(r.ts ?? (typeof r.data.date_raw === "number" ? r.data.date_raw * 1000 : null)), { csv: each("date_raw"), kind: "timestamp" }),
  col("play", "▶", 46, () => "", { render: (r) => <PlayButton m={r.media[0]} /> }),
  fcol(["sender", "caller", "number"], t("Caller"), 240, { kind: "primary" }),
  col("duration", t("Duration"), 100, duration, { csv: csvDuration(t("Duration")), className: "table-cell--num" }),
  col("state", t("State"), 140, (r) => (typeof r.data.trashed_date_raw === "number" && r.data.trashed_date_raw > 0 ? t("in trash") : ""), { csv: each("trashed_date_raw"), render: (r) => (typeof r.data.trashed_date_raw === "number" && r.data.trashed_date_raw > 0 ? <span className="cell-alert">{t("in trash")}</span> : null) }),
  fcol(["receiver", "account"], t("Account"), 200)
];
KINDS.notes = () => [
  { ...TS, label: t("Changed") },
  fcol(["title", "name"], t("Title"), 240, { kind: "primary" }),
  fcol(NOTE_TEXT, t("Beginning"), 420, { kind: "text", render: (r) => dim("", first(r.data, NOTE_TEXT)) }),
  fcol(["folder", "label"], t("Folder"), 150)
];
KINDS.browser_downloads = (c) => [
  TS,
  col("file", t("File"), 300, (r) => leaf(first(r.data, DL_FILE)), { csv: [raw(t("File"), ...DL_FILE)], kind: "primary" }),
  col("from", t("From"), 200, (r) => hostOf(first(r.data, ["url", "final_url", "tab_url", "referrer"])), { csv: [raw(t("From"), "url", "final_url", "tab_url", "referrer")] }),
  col("size", t("Size"), 100, (r) => bytes(r.data, ["total_bytes", "file_size", "received_bytes"]), { csv: [raw(t("Size"), "total_bytes", "file_size")], className: "table-cell--num" }),
  col("state", t("State"), 120, (r) => downloadState(r.data), { csv: each("received_bytes"), render: (r) => (downloadState(r.data) === t("incomplete") ? <span className="cell-alert">{t("incomplete")}</span> : downloadState(r.data)) }),
  source(c)
];
KINDS.browser_cookies = (c) => [
  TS,
  col("website", t("Website"), 240, (r) => first(r.data, ["host", "domain"]).replace(/^\./, ""), { csv: [raw(t("Website"), "host", "domain")], kind: "primary" }),
  fcol(["name"], t("Name"), 220),
  col("expires", t("Expires"), 170, (r) => (typeof r.data.expires === "string" ? formatTime(Date.parse(r.data.expires)) : ""), { csv: [raw(t("Expires"), "expires")], kind: "timestamp" }),
  col("flags", "", 150, (r) => [r.data.secure === true ? "HTTPS" : "", r.data.httponly === true ? "HttpOnly" : ""].filter(Boolean).join(" · "), { csv: each("secure", "httponly") }),
  source(c)
];
KINDS.browser_forms = (c) => [
  TS,
  col("entered", t("Entered"), 320, (r) => first(r.data, ["value", "full_name", "name", "email", "phone", "street"]) || [first(r.data, ["first_name"]), first(r.data, ["last_name"])].filter(Boolean).join(" "), { csv: [raw(t("Entered"), "value", "full_name", "name", "email", "phone", "street"), ...each("first_name", "last_name")], kind: "primary" }),
  fcol(["field_name"], t("Field"), 220, { render: (r) => dim("", first(r.data, ["field_name"])) }),
  col("used", t("Used"), 90, (r) => text(r.data.count ?? r.data.use_count ?? r.data.times_used), { csv: [raw(t("Used"), "count", "use_count", "times_used")], className: "table-cell--num" }),
  source(c)
];
KINDS.notifications = (c) => [
  TS,
  col("app", t("App"), 280, (r) => [appName(c.meta, first(r.data, APP_ID)), first(r.data, APP_ID)].filter(Boolean).join(" · ") || (c.desc(r) ? appOf(c.desc(r)!).label : ""), { csv: [raw(t("App"), ...APP_ID)], kind: "primary", render: (r) => appCell(c, r, first(r.data, APP_ID) ? "" : c.desc(r) ? appOf(c.desc(r)!).label : "") }),
  col("action", t("Action"), 140, (r) => words(first(r.data, ["event", "status", "notification_type", "type"])), { csv: [raw(t("Action"), "event", "status", "notification_type", "type")] }),
  col("content", t("Content"), 380, (r) => [first(r.data, ["title", "sender"]), first(r.data, ["body", "subtitle"])].filter(Boolean).join(": "), { csv: [raw(t("Title"), "title", "sender"), raw(t("Text"), "body", "subtitle")], kind: "text" }),
  source(c)
];
KINDS.power = (c) => [
  TS,
  col("event", t("Event"), 320, (r) => powerEvent(r.data, c.desc(r)), { csv: [raw(t("Event"), "event", "state", "battery_status", "title"), ...each("plugged_in")], kind: "primary" }),
  col("value", t("Value"), 110, (r) => (num(r.data, ["battery_level", "percent", "displayed"]) !== null ? `${Math.round(num(r.data, ["battery_level", "percent", "displayed"])!)} %` : ""), { csv: [raw(`${t("Value")} (%)`, "battery_level", "percent", "displayed")], className: "table-cell--num" }),
  fcol(["process", "trigger", "reason", "user", "charger", "source"], t("Trigger"), 260),
  source(c)
];
KINDS.health = (c) => [
  { ...TS, label: t("Start") },
  col("measure", t("Measurement"), 280, (r) => titleParts(c.desc(r)).event),
  col("value", t("Value"), 220, (r) => healthValue(r.data), { csv: each(...HEALTH_VALUES), kind: "primary" }),
  col("duration", t("Duration"), 110, duration, { csv: csvDuration(t("Duration")), className: "table-cell--num" }),
  fcol(["device", "source_name", "name"], t("Device"), 180)
];
KINDS.network = (c) => [
  TS,
  col("program", t("Program"), 340, (r) => leaf(first(r.data, ["process_name", "bundle_name", "app", "bundle_id", "ssid", "name", "address", "setting"])), { csv: [raw(t("Program"), "process_name", "bundle_name", "app", "bundle_id", "ssid", "name", "address", "setting")], kind: "primary" }),
  col("sent", t("Sent"), 110, (r) => (sum(r.data, ["bytes_sent", "wifi_out", "wwan_out", "wired_out"]) ? formatBytes(sum(r.data, ["bytes_sent", "wifi_out", "wwan_out", "wired_out"])!) : ""), { csv: each("bytes_sent", "wifi_out", "wwan_out", "wired_out"), className: "table-cell--num" }),
  col("received", t("Received"), 110, (r) => (sum(r.data, ["bytes_received", "wifi_in", "wwan_in", "wired_in"]) ? formatBytes(sum(r.data, ["bytes_received", "wifi_in", "wwan_in", "wired_in"])!) : ""), { csv: each("bytes_received", "wifi_in", "wwan_in", "wired_in"), className: "table-cell--num" }),
  fcol(["user", "ip_address", "bssid", "value"], t("Account"), 200),
  source(c)
];
KINDS.bluetooth = (c) => [
  TS,
  fcol(["name", "model", "identifier"], t("Device"), 280, { kind: "primary" }),
  fcol(["default_name", "model", "manufacturer"], t("Type"), 200),
  fcol(["mac_address", "address", "bluetooth_address"], t("Address"), 190, { className: "table-cell--code" }),
  source(c)
];
KINDS.apps = (c) => [
  TS,
  col("app", t("App"), 360, (r) => [first(r.data, ["name", "title", "service"]), first(r.data, APP_ID)].filter(Boolean).join(" · "), { csv: [raw(t("App"), "name", "title", "service"), raw("ID", ...APP_ID)], kind: "primary", render: (r) => appCell(c, r, first(r.data, ["name", "title", "service"])) }),
  fcol(["version"], t("Version"), 110),
  fcol(["account", "developer", "artist", "publisher"], t("Account"), 220),
  source(c)
];
KINDS.sim = (c) => [
  TS,
  fcol(["phone_number", "mdn", "reported_phone_number"], t("Phone"), 220, { kind: "primary" }),
  fcol(["carrier", "operator", "cb_id", "label", "text"], t("Carrier"), 240),
  col("kind", t("Type"), 110, (r) => (r.data.esim === true ? "eSIM" : first(r.data, ["sim_type"]).toUpperCase()), { csv: [raw(t("Type"), "sim_type"), raw("eSIM", "esim")] }),
  fcol(["imsi", "last_good_imsi", "last_known_iccid"], "IMSI / ICCID", 220, { className: "table-cell--code" }),
  source(c)
];
KINDS.hidden_data = () => [
  TS,
  col("file", t("File"), 300, (r) => first(r.data, ["name", "file"]) || leaf(r.path), { csv: [raw(t("File"), "name", "file")], kind: "primary", render: (r) => (r.data.system === true ? dim("", first(r.data, ["name"])) : first(r.data, ["name", "file"]) || leaf(r.path)) }),
  col("finding", t("Finding"), 300, (r) => [words(first(r.data, ["hidden_reason", "encryption", "indicator"])), first(r.data, ["stream"])].filter(Boolean).join(" · "), { csv: [raw(t("Finding"), "hidden_reason", "encryption", "indicator"), ...each("stream")] }),
  col("size", t("Size"), 100, (r) => bytes(r.data, ["size"]), { csv: [raw(t("Size"), "size")], className: "table-cell--num" })
];
KINDS.credentials = (c) => [
  TS,
  fcol(["username", "label", "name", "summary"], t("Account"), 280, { kind: "primary" }),
  col("for", t("For"), 240, (r) => hostOf(first(r.data, ["origin_url", "action_url"])) || first(r.data, ["realm", "access_group", "extension"]), { csv: [raw(t("For"), "origin_url", "action_url", "realm", "access_group", "extension")] }),
  col("password", t("Password"), 220, (r) => passwordState(r.data), { csv: each("password_bytes", "never_save"), render: (r) => (r.data.never_save === true ? <span className="cell-alert">{t("never save")}</span> : dim("", passwordState(r.data))) }),
  col("used", t("Used"), 90, (r) => text(r.data.times_used), { csv: [raw(t("Used"), "times_used")], className: "table-cell--num" }),
  source(c)
];
KINDS.clipboard = (c) => [
  TS,
  fcol(["text", "html_text", "uri"], t("Content"), 520, { kind: "primary" }),
  fcol(["type_label"], t("Type"), 110),
  col("length", t("Length"), 90, (r) => (first(r.data, ["text"]) ? String(first(r.data, ["text"]).length) : ""), { className: "table-cell--num" }),
  source(c)
];

/** Program runs (Prefetch, ShimCache, BAM, UserAssist): the program, how often, and which trace says so. */
const execution = (c: Ctx): Column[] => [
  TS,
  col("program", t("Program"), 240, (r) => leaf(first(r.data, PROGRAM)), { csv: [raw(t("Program"), ...PROGRAM)], kind: "primary" }),
  col("runs", t("Runs"), 80, (r) => text(r.data.run_count), { csv: [raw(t("Runs"), "run_count")], className: "table-cell--num" }),
  col("evidence", t("Trace"), 150, (r) => shortTitle(c.desc(r)), { render: (r) => mark(shortTitle(c.desc(r))) }),
  fcol(["path", "program"], t("Path"), 420, { kind: "path" })
];
/** A description records program runs if it names a program and is one of the execution traces. */
const isExecution = (d: DescriptionInfo) => (d.category === "activity" || d.category === "apps") && d.fields.some((f) => f.name === "executable" || f.name === "program" || f.name === "executed" || f.name === "run_count");

/** Places of every kind: coordinates as one value, accuracy and stay with their unit. */
const places = (c: Ctx): Column[] => [
  TS,
  col("kind", t("Type"), 240, (r) => c.desc(r)?.title ?? r.descriptionId),
  col("coordinates", t("Coordinates"), 190, (r) => coordinates(r.data), { csv: [raw(readableLabel("latitude"), "latitude", "lat"), raw(readableLabel("longitude"), "longitude", "lon", "lng")], kind: "primary", render: (r) => (coarse(r.data) ? dim("", coordinates(r.data)) : coordinates(r.data)) }),
  col("accuracy", t("Accuracy"), 110, (r) => accuracy(r.data), { csv: [raw(t("Accuracy"), ...ACCURACY)], className: "table-cell--num", render: (r) => (coarse(r.data) ? dim("", accuracy(r.data)) : accuracy(r.data)) }),
  col("stay", t("Stay"), 110, duration, { csv: csvDuration(t("Stay")), className: "table-cell--num" }),
  fcol(["label", "custom_label", "name", "title", "ssid", "address", "location"], t("Name"), 220)
];
for (const k of ["location", "wifi_location", "cell"]) KINDS[k] = places;

/** Kind of the selection, if it holds exactly one that has its own columns (not for a single collection: there every field has its column). */
export function selectionKind(nav: Nav, meta: CaseMeta): string | null {
  if (nav.description || navKind(nav.category) || nav.group === "all") return null;
  const ds = descriptionsFor(nav, meta);
  const filled = ds.filter((d) => d.count > 0);
  const used = filled.length ? filled : ds;
  if (used.length && used.every(isExecution)) return "execution";
  const kinds = new Set(used.map((d) => d.category));
  if (kinds.size !== 1) return null;
  const [kind] = kinds;
  return KINDS[kind] ? kind : null;
}

/** What a whole kind of record does not say, for the status line (e.g. tower positions are not device positions). */
export function kindNote(nav: Nav, meta: CaseMeta): string {
  const kind = selectionKind(nav, meta);
  return kind === "cell" || kind === "wifi_location" ? t("Position of the antenna, not of the device") : "";
}

/** Columns of the kind of the selection, or null when the general ones (time, type, content) apply. */
export function kindColumns(nav: Nav, meta: CaseMeta): Column[] | null {
  const kind = selectionKind(nav, meta);
  if (!kind) return null;
  const byId = new Map(meta.descriptions.map((d) => [d.id, d]));
  const c: Ctx = { meta, desc: (r) => byId.get(r.descriptionId) };
  return kind === "execution" ? execution(c) : [...KINDS[kind](c), PATH_COLUMN];
}

/**
 * CSV columns of a table. For a kind with its own columns: time and type, what the table shows (the
 * stored values), then content and path. A column without a stored value of its own (source: the
 * type names it; play button) is left out: an empty one would read like "nothing recorded".
 */
export function csvColumnsOf(columns: Column[], kinded: boolean, meta: CaseMeta): CsvColumn[] {
  const own = columns.flatMap((c): CsvColumn[] => (typeof c.csv === "string" ? [{ key: c.csv, label: c.label }] : (c.csv ?? (c.key.startsWith("p.") ? [] : [{ key: c.key, label: c.label }]))));
  if (!kinded) return own;
  const general = genericColumns(meta).map((c) => ({ key: c.key, label: c.label }));
  const taken = new Set(general.map((c) => c.key));
  return [...general.slice(0, 2), ...own.filter((c) => !taken.has(c.key) && taken.add(c.key)), ...general.slice(2)];
}

// ------------------------------------------------------------------ detail area

export type Fact = { text: string; tone?: "alert" };
export type DetailHead = { kicker: string; title: string; facts: Fact[] };

/** Top of the detail area: a line naming the kind, what the record is about as the title, and its main facts as marks. */
export function detailHead(record: ArtifactRow, d: DescriptionInfo | undefined, meta: CaseMeta): DetailHead {
  const data = record.data && typeof record.data === "object" ? (record.data as Data) : {};
  const app = d ? appOf(d).label : "";
  const kicker = [d?.title ?? record.descriptionId, app && app !== d?.title ? app : ""].filter(Boolean).join(" · ");
  const fallback = summary(d, data).split(" · ")[0] || d?.title || record.descriptionId;
  const facts: Fact[] = [];
  const dur = durationOf(data);
  let title = "";
  switch (d?.category) {
    case "calls": {
      const dir = callDirection(data);
      title = first(data, PERSON) || first(data, NUMBER);
      const outcome = callOutcome(data);
      if (dir !== "unknown" || outcome) facts.push({ text: callLabel(dir, outcome), tone: outcome === "missed" ? "alert" : undefined });
      if (dur !== null) facts.push({ text: `${t("Duration")} ${formatDuration(dur)}` });
      const where = first(data, ["location", "geocoded_location", "country_code"]);
      if (where) facts.push({ text: where });
      break;
    }
    case "contacts":
      title = contactName(data);
      break;
    case "email":
      title = first(data, ["subject", "title"]);
      break;
    case "browser_history":
    case "browser_bookmarks":
    case "searches": {
      title = first(data, ["term", "query"]) || first(data, TITLE) || hostOf(first(data, ["url"]));
      const host = hostOf(first(data, ["url"]));
      if (host && host !== title) facts.push({ text: host });
      break;
    }
    case "calendar":
      title = first(data, TITLE);
      if (allDay(data)) facts.push({ text: t("all-day") });
      else if (dur !== null) facts.push({ text: formatDuration(dur) });
      break;
    case "app_usage": {
      const id = first(data, APP_ID);
      title = appName(meta, id) || id;
      if (dur !== null) facts.push({ text: formatDuration(dur) });
      break;
    }
    case "location":
    case "wifi_location":
    case "cell":
      title = first(data, ["label", "custom_label", "name", "ssid"]) || coordinates(data);
      if (accuracy(data)) facts.push({ text: accuracy(data) });
      if (dur !== null) facts.push({ text: `${t("Stay")} ${formatDuration(dur)}` });
      break;
    case "logs": {
      title = first(data, ["provider", "program", "threat", "channel"]);
      if (data.event_id !== undefined && data.event_id !== null) facts.push({ text: `${t("Event")} ${text(data.event_id)}` });
      const l = eventLevel(data.level);
      if (l) facts.push({ text: l.text, tone: l.tone === "error" ? "alert" : undefined });
      break;
    }
    case "accounts": {
      title = first(data, ACCOUNT);
      const a = accountAction(data.event_id);
      if (a) facts.push({ text: a.text, tone: a.alert ? "alert" : undefined });
      if (logonType(data.logon_type)) facts.push({ text: logonType(data.logon_type) });
      break;
    }
    case "extension_mismatch": {
      title = first(data, ["name"]);
      const found = first(data, ["detected_type"]);
      const original = first(data, ["original_filename"]);
      if (original) facts.push({ text: t("renamed from {name}", { name: original }), tone: "alert" });
      else if (found && !UNKNOWN.test(found)) facts.push({ text: `${first(data, ["extension"])} → ${found}`, tone: "alert" });
      break;
    }
    case "social":
      title = first(data, ["author_name", "channel_name", "name", "author_username", "username"]);
      break;
    case "voicemail":
      title = first(data, ["sender", "caller", "number"]);
      if (dur !== null) facts.push({ text: formatDuration(dur) });
      break;
    case "notes":
      title = first(data, ["title", "name"]);
      if (data.marked_for_deletion === true || data.is_deleted === 1) facts.push({ text: t("Deleted"), tone: "alert" });
      break;
    case "browser_downloads":
      title = leaf(first(data, DL_FILE));
      if (bytes(data, ["total_bytes", "file_size"])) facts.push({ text: bytes(data, ["total_bytes", "file_size"]) });
      if (downloadState(data)) facts.push({ text: downloadState(data), tone: downloadState(data) === t("incomplete") ? "alert" : undefined });
      if (hostOf(first(data, ["url", "final_url"]))) facts.push({ text: hostOf(first(data, ["url", "final_url"])) });
      break;
    case "browser_cookies":
      title = first(data, ["host", "domain"]).replace(/^\./, "");
      if (first(data, ["name"])) facts.push({ text: first(data, ["name"]) });
      break;
    case "browser_forms":
      title = first(data, ["value", "full_name", "name", "email"]);
      break;
    case "notifications":
      title = appName(meta, first(data, APP_ID)) || first(data, APP_ID) || first(data, ["title"]);
      if (first(data, ["event", "status"])) facts.push({ text: words(first(data, ["event", "status"])) });
      break;
    case "power":
      title = powerEvent(data, d);
      break;
    case "health":
      title = healthValue(data);
      if (dur !== null) facts.push({ text: formatDuration(dur) });
      break;
    case "network":
      title = leaf(first(data, ["process_name", "bundle_name", "app", "bundle_id", "ssid", "name"]));
      break;
    case "bluetooth":
      title = first(data, ["name", "model"]);
      break;
    case "apps":
      title = first(data, ["name", "title", "service"]) || appName(meta, first(data, APP_ID)) || first(data, APP_ID);
      if (first(data, ["version"])) facts.push({ text: `${t("Version")} ${first(data, ["version"])}` });
      break;
    case "sim":
      title = first(data, ["phone_number", "mdn", "reported_phone_number"]);
      break;
    case "hidden_data":
      title = first(data, ["name", "file"]);
      if (first(data, ["hidden_reason", "encryption", "indicator"])) facts.push({ text: words(first(data, ["hidden_reason", "encryption", "indicator"])), tone: "alert" });
      break;
    case "credentials":
      title = first(data, ["username", "label", "name"]);
      if (hostOf(first(data, ["origin_url"]))) facts.push({ text: hostOf(first(data, ["origin_url"])) });
      if (passwordState(data)) facts.push({ text: passwordState(data) });
      break;
    case "clipboard": {
      const s = first(data, ["text", "html_text", "uri"]);
      title = s.length > 60 ? `${s.slice(0, 60)}…` : s;
      break;
    }
    default:
      if (d && isExecution(d)) {
        title = leaf(first(data, PROGRAM));
        if (typeof data.run_count === "number") facts.push({ text: `${t("Runs")} ${data.run_count}` });
      }
      break;
  }
  return { kicker, title: cleanMarkup(title || fallback), facts };
}

/** E-mail to read: sender, recipient and text, as far as the record has them. */
export function mailOf(record: ArtifactRow, d: DescriptionInfo | undefined): { from: string; to: string; cc: string; body: string; html: string; headers: string; fields: string[] } | null {
  if (d?.category !== "email") return null;
  const data = record.data as Data;
  // Every field read here is noted, so the general field list can leave it out.
  const used: string[] = [];
  const take = (names: string[]): string => {
    const n = names.find((x) => text(data[x]));
    if (!n) return "";
    used.push(n);
    return text(data[n]);
  };
  const pair = (names: string[], addresses: string[]): string => [take(names), take(addresses)].filter((v, i, a) => v && a.indexOf(v) === i).join(" · ");
  const m = {
    from: pair(["sender", "from_name"], ["sender_address", "from_address", "from"]) || take(MAIL_FROM),
    to: pair(["recipient", "to_name"], ["recipient_address", "to_address", "to", "recipients"]),
    cc: take(["cc"]),
    body: take(["body", "text", "snippet", "summary", "preview"]),
    html: take(["html", "body_html", "html_body"]),
    headers: take(["headers", "raw_headers", "header"])
  };
  // The subject is the title of the viewer.
  take(["subject", "title"]);
  return m.from || m.to || m.body ? { ...m, fields: used } : null;
}

/** Call to read: the other party, the direction and the duration, as far as the record has them. */
export function callOf(record: ArtifactRow, d: DescriptionInfo | undefined): { name: string; number: string; direction: Direction; outcome: CallOutcome | null; duration: number | null; /** Fields the call block shows as they are. */ fields: string[] } | null {
  if (d?.category !== "calls") return null;
  const data = record.data as Data;
  const name = first(data, PERSON);
  const number = first(data, NUMBER);
  // The direction is a reading of several fields (type, state, flags): those stay in the field list.
  const durationKey = Object.entries(data).find(([k, v]) => durationField(k, v) !== null)?.[0] ?? null;
  return { name, number: number === name ? "" : number, direction: callDirection(data), outcome: callOutcome(data), duration: durationOf(data), fields: named(keyOf(data, PERSON), keyOf(data, NUMBER), durationKey) };
}

/** All values of the named fields: a list as stored, or a text that lists several (comma, semicolon, line break). */
function many(data: Data, names: string[]): string[] {
  const out: string[] = [];
  for (const n of names) {
    const v = data[n];
    const parts = Array.isArray(v) ? v.map((x) => text(x)) : text(v).split(/[,;\n]+/);
    for (const p of parts) {
      const s = cleanMarkup(p).trim();
      if (s && !out.includes(s)) out.push(s);
    }
  }
  return out;
}

/** Identifiers of a contact as the record names them: phone numbers, e-mail addresses, accounts. */
export function contactIdentifiers(record: ArtifactRow, d: DescriptionInfo | undefined): Array<{ kind: "phone" | "email" | "account"; value: string }> {
  if (d?.category !== "contacts") return [];
  const data = record.data as Data;
  const phones = many(data, PHONES);
  const mails = many(data, CONTACT_MAILS).filter((v) => v.includes("@"));
  const accounts = many(data, CONTACT_ACCOUNTS).filter((v) => !phones.includes(v) && !mails.includes(v));
  return [...phones.map((value) => ({ kind: "phone" as const, value })), ...mails.map((value) => ({ kind: "email" as const, value })), ...accounts.map((value) => ({ kind: "account" as const, value }))];
}

/** Number of identifiers the contact block lists; further ones stand in the field list only. */
export const CONTACT_IDS_SHOWN = 6;

/** Fields of a contact whose values the identifier block shows completely. */
export function contactShownFields(record: ArtifactRow, d: DescriptionInfo | undefined): string[] {
  const shown = new Set(contactIdentifiers(record, d).slice(0, CONTACT_IDS_SHOWN).map((x) => x.value));
  if (!shown.size) return [];
  const data = record.data as Data;
  return [...PHONES, ...CONTACT_MAILS, ...CONTACT_ACCOUNTS].filter((n) => {
    const parts = many(data, [n]);
    return parts.length > 0 && parts.every((v) => shown.has(v));
  });
}

/** Web address of a record of the web kinds, with its host and the search term it carries. */
export function urlOf(record: ArtifactRow, d: DescriptionInfo | undefined): { url: string; host: string; search: ReturnType<typeof searchTermOf> } | null {
  if (!d || !["browser_history", "browser_bookmarks", "searches", "browser_downloads"].includes(d.category)) return null;
  const url = first(record.data as Data, ["url"]);
  return url ? { url, host: hostOf(url), search: searchTermOf(url) } : null;
}

// ------------------------------------------------------------------ general columns

/**
 * The general columns "Type" and "Content" drawn calmly: a dot in the colour of the record group
 * before the type; of the content the first part strong and the rest dimmed, a deleted record
 * marked at the end. Text, filter, sorting and export of the columns stay as they are.
 */
export function quietColumns(columns: Column[], meta: CaseMeta): Column[] {
  const byId = new Map(meta.descriptions.map((d) => [d.id, d]));
  return columns.map((c) => {
    if (c.render) return c;
    if (c.key === "description")
      return {
        ...c,
        render: (r: ArtifactRow) => (
          <span className="type-cell">
            <span className="st-dot" data-group={byId.get(r.descriptionId)?.group} aria-hidden="true" />
            <span className="type-cell__text">
              <Hl text={c.value(r)} cell />
            </span>
          </span>
        )
      };
    if (c.key === "summary")
      return {
        ...c,
        render: (r: ArtifactRow) => {
          const s = displaySummary(byId.get(r.descriptionId), r.data) || "–";
          const cut = s.indexOf(" · ");
          return (
            <span className="content-cell">
              <span className="content-cell__main">
                <Hl text={cut < 0 ? s : s.slice(0, cut)} cell />
              </span>
              {cut >= 0 ? (
                <span className="content-cell__meta">
                  <Hl text={s.slice(cut + 3)} cell />
                </span>
              ) : null}
              {r.deleted ? <span className="st-pill st-pill--del">{t("Deleted")}</span> : null}
            </span>
          );
        }
      };
    return c;
  });
}
