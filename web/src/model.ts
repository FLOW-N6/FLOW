import type { ArtifactRow, CaseMeta, DescriptionInfo, ListKind, ListPolicy } from "./adapter";
import { formatBytes, formatIso, formatTime, formatWallClock } from "./format";
import { chatSummary, speakingKey, summary } from "./summary";
import { readableLabel, readableStructured, readableValue } from "./readable";
import type { ReactNode } from "react";
import { t } from "./i18n";

/**
 * Current position in the data tree: group › category › (app) › description file. `app` is the
 * app node within a category (see [`appOf`]); without `description` it selects all collections of
 * that app in the category.
 */
export type Nav = { group: string; category: string | null; description: string | null; app?: string | null };

export const ALL_NAV: Nav = { group: "all", category: null, description: null };

export function groupLabel(meta: CaseMeta, key: string): string {
  if (key === "all") return t("All");
  return meta.groups.find((g) => g.key === key)?.label ?? key;
}

/** Subcategories by file kind of the medium (across all descriptions, i.e. also chat attachments):
 *  `nav.category` then carries `kind:<filekind>`. Keys like `MEDIA_KINDS`/`DOCUMENT_KINDS` in the adapter. */
export const MEDIA_KINDS = ["images", "video", "audio", "media-other"] as const;
export const DOCUMENT_KINDS = ["word", "excel", "powerpoint", "writer", "calc", "impress", "pdf", "text", "documents-other"] as const;
const KIND_PREFIX = "kind:";
export const kindCategory = (kind: string) => `${KIND_PREFIX}${kind}`;
/** File kind of a subcategory (`kind:<filekind>`) or null. */
export const navKind = (category: string | null | undefined): string | null => (category?.startsWith(KIND_PREFIX) ? category.slice(KIND_PREFIX.length) : null);

export function kindLabel(kind: string): string {
  switch (kind) {
    case "images":
      return t("Images");
    case "video":
      return t("Video");
    case "audio":
      return t("Audio");
    case "word":
      return t("Word");
    case "excel":
      return t("Excel");
    case "powerpoint":
      return t("PowerPoint");
    case "writer":
      return t("OpenDocument text");
    case "calc":
      return t("OpenDocument spreadsheet");
    case "impress":
      return t("OpenDocument presentation");
    case "pdf":
      return t("PDF");
    case "text":
      return t("Text");
    default:
      return t("More");
  }
}

/** File kind of a medium from its MIME type; like `KIND_EXPR` in the adapter. */
export function mediaKind(mime: string | null | undefined): string {
  const m = mime ?? "";
  if (m.startsWith("image/")) return "images";
  if (m.startsWith("video/")) return "video";
  if (m.startsWith("audio/")) return "audio";
  if (m === "application/pdf") return "pdf";
  if (m === "application/msword" || m === "application/vnd.openxmlformats-officedocument.wordprocessingml.document" || m === "application/rtf") return "word";
  if (m === "application/vnd.ms-excel" || m === "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet") return "excel";
  if (m === "application/vnd.ms-powerpoint" || m === "application/vnd.openxmlformats-officedocument.presentationml.presentation") return "powerpoint";
  if (m === "application/vnd.oasis.opendocument.text") return "writer";
  if (m === "application/vnd.oasis.opendocument.spreadsheet") return "calc";
  if (m === "application/vnd.oasis.opendocument.presentation") return "impress";
  if (m.startsWith("text/")) return "text";
  if (m.startsWith("application/vnd.apple.")) return "documents-other";
  return "media-other";
}

export function categoryLabel(meta: CaseMeta, key: string): string {
  const kind = navKind(key);
  if (kind) return kindLabel(kind);
  for (const g of meta.groups) {
    const c = g.categories.find((c) => c.key === key);
    if (c) return c.label;
  }
  return key;
}

/* ---------- App nodes in the data tree ----------
   Within a category the collections are grouped by app, so that e.g. "WhatsApp messages" from iOS
   and from Android sit under one "WhatsApp" node. Derived from the catalog fields `app.name` /
   `app.package`; nothing in the case data changes. */

/** Same app under different names per platform: package → display name. */
const APP_ALIASES: Record<string, string> = {
  "net.whatsapp.WhatsApp": "WhatsApp",
  "com.whatsapp": "WhatsApp",
  "com.facebook.Messenger": "Facebook Messenger",
  "com.facebook.orca": "Facebook Messenger",
  "org.mozilla.firefox": "Firefox",
  "org.mozilla.ios.Firefox": "Firefox",
  "com.apple.MobileSMS": "SMS / MMS / iMessage",
  "com.android.providers.telephony": "SMS / MMS / iMessage",
  "com.apple.MobileAddressBook": "Contacts",
  "com.android.providers.contacts": "Contacts",
  "com.apple.mobilecal": "Calendar",
  "com.android.providers.calendar": "Calendar"
};
/** Per description (same package, different store): description id prefix → display name. */
const APP_ALIASES_BY_ID: Array<[string, string]> = [
  // The Android call log lives in the contacts provider; as an app it is the phone.
  ["android/com.android.providers.contacts/call", "Phone"],
  ["ios/com.apple.mobilephone/", "Phone"]
];
/**
 * System components that only record traces of other apps (e.g. "message sent via app intent").
 * In "Communication" and "Web & browser" they are collected under "System traces" instead of
 * standing between the messengers and browsers; elsewhere (activities) they are the primary source.
 */
const SYSTEM_TRACE_PACKAGES = new Set(["com.apple.biome", "com.apple.coreduet", "com.apple.corerecents", "com.apple.LaunchServices"]);
const SYSTEM_TRACE_GROUPS = new Set(["communication", "web"]);
export const SYSTEM_APP = "__system";

export const PLATFORM_LABELS: Record<string, string> = { android: "Android", ios: "iOS", linux: "Linux", macos: "macOS", windows: "Windows", chromeos: "ChromeOS" };

/** App node of a description: `key` groups (case-insensitive name), `label` is shown. */
export function appOf(d: DescriptionInfo): { key: string; label: string } {
  const pkg = d.app?.package ?? "";
  if (SYSTEM_TRACE_GROUPS.has(d.group) && SYSTEM_TRACE_PACKAGES.has(pkg)) return { key: SYSTEM_APP, label: t("System traces") };
  const label = APP_ALIASES_BY_ID.find(([p]) => d.id.startsWith(p))?.[1] ?? APP_ALIASES[pkg] ?? d.app?.name ?? (pkg || d.title);
  return { key: label.toLowerCase(), label };
}

/** Categories in which "only metadata" is a meaningful property (the content is the message). */
const CONTENT_CATEGORIES = new Set(["messaging", "social", "email"]);
const CONTENT_FIELD = /^(body|text|content|caption|snippet|message|body_html|title_text)$/;

/**
 * Collection without message content: who/when/with whom, but no text or media – e.g. chat lists,
 * Telegram messages whose text is in an undecoded blob, Snapchat message metadata. Only in
 * messages, social media and email; `false` elsewhere.
 */
export function isMetadataOnly(d: DescriptionInfo): boolean {
  if (!CONTENT_CATEGORIES.has(d.category)) return false;
  if (d.views?.chat || d.views?.gallery) return false;
  return !d.fields.some((f) => f.type === "media_ref" || (f.type === "string" && CONTENT_FIELD.test(f.name)));
}

/** Collections of an app node within a category. */
export function appDescriptions(meta: CaseMeta, category: string, app: string): DescriptionInfo[] {
  return meta.descriptions.filter((d) => !d.hidden && d.category === category && appOf(d).key === app);
}

/** Display name of an app node (for breadcrumbs). */
export function appLabel(meta: CaseMeta, category: string, app: string): string {
  const d = appDescriptions(meta, category, app)[0];
  return d ? appOf(d).label : app;
}

export function descriptionsFor(nav: Nav, meta: CaseMeta): DescriptionInfo[] {
  if (nav.description) return meta.descriptions.filter((d) => d.id === nav.description);
  // A file kind belongs to no description: its records come from arbitrary collections.
  if (navKind(nav.category)) return [];
  if (nav.category && nav.app) return appDescriptions(meta, nav.category, nav.app);
  if (nav.category) return meta.descriptions.filter((d) => !d.hidden && d.category === nav.category);
  if (nav.group !== "all") return meta.descriptions.filter((d) => !d.hidden && d.group === nav.group);
  return meta.descriptions;
}

/** Scope of a query (parameters description/category/group). */
export function navQuery(nav: Nav, meta: CaseMeta) {
  if (nav.description) return { description: nav.description };
  const kind = navKind(nav.category);
  if (kind) return { kind };
  if (nav.category && nav.app) return { descriptions: appDescriptions(meta, nav.category, nav.app).map((d) => d.id).join(",") };
  if (nav.category) return { category: nav.category };
  // "Media" and "Documents" as a whole: all their file kinds, for documents including notes.
  if (nav.group === "media") return { kind: MEDIA_KINDS.join(",") };
  if (nav.group === "documents") return { kind: `${DOCUMENT_KINDS.join(",")},notes` };
  if (nav.group !== "all") return { group: nav.group };
  return {};
}

/**
 * Descriptions that decide the view: only those with data in the case. An empty
 * description in the catalog (e.g. iOS attachments in an Android case) should not turn "Messages" into a
 * gallery nor prevent the chat view. If everything is empty, all count.
 */
function viewDescriptions(nav: Nav, meta: CaseMeta): DescriptionInfo[] {
  const ds = descriptionsFor(nav, meta);
  const filled = ds.filter((d) => d.count > 0);
  return filled.length ? filled : ds;
}

export function isChatSelection(nav: Nav, meta: CaseMeta): boolean {
  if (!nav.category && !nav.description) return false;
  const ds = viewDescriptions(nav, meta);
  return ds.length > 0 && ds.every((d) => !!d.views?.chat);
}

/** Group "Documents" without notes: files that can be shown as thumbnails (first page). */
const isDocumentFiles = (nav: Nav) => nav.group === "documents" && !nav.description && (nav.category === null || !!navKind(nav.category));
export const hasGallery = (nav: Nav, meta: CaseMeta) =>
  nav.group === "media" || isDocumentFiles(nav) || (nav.group !== "all" && viewDescriptions(nav, meta).some((d) => !!d.views?.gallery));
/**
 * Does the selection start in the gallery? Only if all descriptions with data have a gallery (or in
 * "Media"). The gallery only shows records with a medium; for a mixed selection (e.g. "Messages"
 * with chats and attachments) all others would vanish – there the table comes first.
 */
export const galleryFirst = (nav: Nav, meta: CaseMeta) =>
  // Documents start in the table; the thumbnails (first page) are the second view there.
  nav.group === "media" || (nav.group !== "all" && nav.group !== "documents" && viewDescriptions(nav, meta).every((d) => !!d.views?.gallery));
/**
 * Does the selection show the map instead of the record viewer? Only if all descriptions with data
 * have a map view: in a mixed selection (e.g. "Communication" with chats, calls and a few shared
 * locations) the map would replace the viewer for records that have no coordinates.
 */
export const hasMap = (nav: Nav, meta: CaseMeta) => {
  if (nav.group === "all") return false;
  const ds = viewDescriptions(nav, meta);
  return ds.length > 0 && ds.every((d) => !!d.views?.map);
};

export type CsvColumn = { key: string; label: string };
export type Column = {
  key: string;
  label: string;
  /** Tooltip addition of the header: the stored field name behind a readable label. */
  hint?: string;
  width: number;
  kind?: "timestamp" | "primary" | "text" | "compact" | "path";
  /** Interpret the column filter as a date (DD.MM.YYYY). */
  date?: boolean;
  value: (r: ArtifactRow) => string;
  /** Cell with markup (the text of `value` stays tooltip and plain form). */
  render?: (r: ArtifactRow) => ReactNode;
  className?: string;
  /** Display only: neither sortable nor filterable (the value is put together from several fields). */
  display?: boolean;
  /** Composed column (`p.*`): its key in the CSV export (`csvComposed`), or the columns of the
   *  stored values it is put together from; without one it is not exported. */
  csv?: string | CsvColumn[];
  /** Filterable but not sortable (decision R2: "Content" is filtered on the stored values; the
   *  shown summary is not stored, so there is nothing honest to sort by). */
  noSort?: boolean;
  /** Column filter as a yes/no choice or a number range instead of free text. */
  filter?: "yesno" | "number";
  /** Label of a stored value in the choice of the column filter. */
  valueLabel?: (value: string) => string;
};

/** Display of a typed field value. */
export function fieldValue(type: string | undefined, v: unknown): string {
  if (v === null || v === undefined || v === "") return "–";
  switch (type) {
    case "datetime":
      return formatIso(v);
    case "boolean":
      return v === true || v === 1 ? t("Yes") : v === false || v === 0 ? t("No") : String(v);
    case "blob": {
      const b = v as { len?: number; sha256?: string };
      return typeof b === "object" ? `${formatBytes(b.len ?? null)} · SHA-256 ${b.sha256 ?? "–"}` : String(v);
    }
    default:
      return typeof v === "object" ? JSON.stringify(v) : String(v);
  }
}

/** Is `field` of the record a time stored as local wall-clock time without zone (ADR 0088):
 *  a field declared `tz: local` or, for a record that is a file itself, a file-system time? */
export const isLocalTime = (r: ArtifactRow, field: string | null | undefined) => !!field && !!r.localTimes?.includes(field);

/** Time of a record in a table: a local time without zone stays its wall-clock time with the
 *  "local" mark, never converted to the display zone (it would pose as a real instant). The
 *  record time (`ts`, no event field `r.field`) comes from `tsField` when it fell back to it. */
export function rowTime(r: ArtifactRow, ms: number | null | undefined, field: string | null | undefined): string {
  const f = r.tsField && !r.field && ms === r.ts ? r.tsField : field;
  return isLocalTime(r, f) ? formatWallClock(ms, t("local")) : formatTime(ms);
}

/** A datetime field of a record (ISO text) for a table; local times as in [`rowTime`]. */
function rowFieldTime(r: ArtifactRow, field: string): string {
  const v = r.data[field];
  if (!isLocalTime(r, field) || typeof v !== "string") return fieldValue("datetime", v);
  const ms = Date.parse(v);
  return Number.isFinite(ms) ? formatWallClock(ms, t("local")) : v;
}

const widthFor = (type: string) => (type === "datetime" ? 200 : type === "integer" || type === "float" || type === "boolean" ? 110 : type === "json" ? 260 : 220);

export function descColumns(d: DescriptionInfo): Column[] {
  const cols: Column[] = [];
  // A record whose primary time is empty shows the time it fell back to, with that field's name.
  const fallback = (r: ArtifactRow) => (r.tsField ? ` (${d.fields.find((f) => f.name === r.tsField)?.label ?? r.tsField})` : "");
  if (d.primaryTime) cols.push({ key: "ts", label: d.fields.find((f) => f.name === d.primaryTime)?.label ?? t("Time"), width: 200, kind: "timestamp", date: true, value: (r) => rowTime(r, r.ts, d.primaryTime) + fallback(r) });
  for (const f of d.fields) {
    if (f.name === d.primaryTime) continue;
    cols.push({
      key: `d.${f.name}`,
      // Without a label from the description the field name in words ("Duration" for
      // `duration_s`), like the detail pane; the stored name stays in the header's tooltip.
      label: f.label ?? readableLabel(f.name),
      hint: f.name,
      width: widthFor(f.type),
      kind: f.type === "datetime" ? "timestamp" : f.type === "string" ? "text" : f.type === "integer" || f.type === "float" ? "compact" : undefined,
      date: f.type === "datetime",
      // Numbers get a range; keys and codes stay text or become a choice (nobody filters an id by range).
      filter: f.type === "boolean" ? "yesno" : (f.type === "integer" || f.type === "float") && !f.key && !/(^|_)(id|pk|rowid|uid|pid|inode|code|type|kind|state|status|flags?|level|cause|reason|result|mode)$/.test(f.name) ? "number" : undefined,
      // Datetime fields keep local times as wall-clock time; durations and sizes with their unit,
      // markup of the source app cleaned (display only: sorting and the column filter work on
      // the stored value).
      value: f.type === "datetime" ? (r) => rowFieldTime(r, f.name) : (r) => readableValue(f.name, r.data[f.name]) ?? fieldValue(f.type, r.data[f.name])
    });
  }
  cols.push(PATH_COLUMN);
  return cols;
}

/** Filters of pictures and videos that are no table column (see the filter panel). */
export type MediaFilter = { origin: string[]; place: "all" | "with" | "without" };
export const NO_MEDIA_FILTER: MediaFilter = { origin: [], place: "all" };

/** Does the selection consist of pictures or videos (the kinds that carry origin and capture data)? */
export const isPictures = (nav: Nav) => {
  const kind = navKind(nav.category);
  return kind === "images" || kind === "video";
};

/** The media filter as column filters (`origin`, `latitude`); empty outside pictures and videos. */
export function mediaFilterQuery(nav: Nav, f: MediaFilter): Record<string, string> {
  if (!isPictures(nav)) return {};
  const q: Record<string, string> = {};
  if (f.origin.length) q["f.c.origin"] = `=${JSON.stringify(f.origin)}`;
  if (f.place === "with") q["f.c.latitude"] = "#-90..90";
  if (f.place === "without") q["f.c.latitude"] = '=[""]';
  return q;
}

/** Table of pictures: capture data as columns (each with its column filter). */
export function pictureColumns(): Column[] {
  const num = (r: ArtifactRow, k: string) => (typeof r.data[k] === "number" ? (r.data[k] as number) : null);
  const txt = (k: string) => (r: ArtifactRow) => (typeof r.data[k] === "string" ? (r.data[k] as string) : "");
  return [
    { key: "ts", label: t("Time"), width: 172, kind: "timestamp", date: true, value: (r) => rowTime(r, r.ts, "mtime") },
    { key: "c.name", label: t("Name"), width: 220, kind: "primary", value: (r) => txt("name")(r) || r.path.split("/").pop() || "" },
    { key: "d.taken", label: t("Taken"), width: 172, kind: "timestamp", date: true, value: (r) => (typeof r.data.taken === "string" ? formatIso(r.data.taken) : txt("taken_local")(r)) },
    { key: "c.camera_model", label: t("Camera"), width: 170, value: txt("camera_model") },
    { key: "p.place", csv: "p.place", label: t("Coordinates"), width: 170, display: true, value: (r) => (num(r, "latitude") !== null && num(r, "longitude") !== null ? `${num(r, "latitude")!.toFixed(5)}, ${num(r, "longitude")!.toFixed(5)}` : "") },
    { key: "p.pixels", csv: "p.pixels", label: t("Dimensions"), width: 120, display: true, value: (r) => (num(r, "width") && num(r, "height") ? `${num(r, "width")} × ${num(r, "height")}` : "") },
    { key: "c.software", label: t("Software"), width: 130, value: txt("software") },
    { key: "c.lens", label: t("Lens"), width: 260, value: txt("lens") },
    { key: "d.size", label: t("Size"), width: 100, className: "table-cell--num", filter: "number", value: (r) => formatBytes(num(r, "size")) },
    PATH_COLUMN
  ];
}

export const PATH_COLUMN: Column = {
  key: "path",
  get label() {
    return t("Path in image");
  },
  width: 300,
  kind: "path",
  value: (r) => r.path
};

/**
 * Summary for display. Where the description has no text field, the plain summary falls back to the
 * first values — the key, the time once more, a code ("266 · 2025-12-22T15:43:34Z · 1"). Shown instead
 * is what the record says: the other fields with their names ("Backlight level 1"). Messages show their
 * text first ([`chatSummary`]). Display only: the column's filter runs on the server over the stored
 * values (not the field names), and the column is not sortable (decision R2).
 */
export function displaySummary(d: DescriptionInfo | undefined, raw: Record<string, unknown>): string {
  // Asked twice per table cell (text and drawing) on every render: remembered per record data. The
  // description is part of the key (a new language gives new description objects).
  const cacheable = !!raw && typeof raw === "object";
  if (cacheable) {
    const hit = summaries.get(raw);
    if (hit && hit.d === d) return hit.s;
  }
  const out = computeDisplaySummary(d, raw);
  if (cacheable) summaries.set(raw, { d, s: out });
  return out;
}

const summaries = new WeakMap<object, { d: DescriptionInfo | undefined; s: string }>();

function computeDisplaySummary(d: DescriptionInfo | undefined, raw: Record<string, unknown>): string {
  const s = summary(d, raw);
  if (!d || !raw || typeof raw !== "object") return s;
  const chat = chatSummary(d, raw, s);
  if (chat !== null) return chat;
  // Same test as the summary itself: a text field with a value, or a key that reads as a name.
  const hasText = d.fields.some((f) => {
    const v = raw[f.name];
    return f.type === "string" && typeof v === "string" && v.trim() !== "" && (!f.key || speakingKey(v));
  });
  if (hasText) return s;
  const parts: string[] = [];
  for (const f of d.fields) {
    if (f.key || f.type === "datetime" || f.type === "json" || f.type === "blob" || f.type === "media_ref") continue;
    const v = raw[f.name];
    if (v === null || v === undefined || v === "") continue;
    parts.push(`${f.label ?? readableLabel(f.name)} ${readableValue(f.name, v) ?? fieldValue(f.type, v)}`);
    if (parts.length === 3) break;
  }
  return parts.length ? parts.join(" · ") : s;
}

export function genericColumns(meta: CaseMeta): Column[] {
  const byId = new Map(meta.descriptions.map((d) => [d.id, d]));
  return [
    { key: "ts", label: t("Time"), width: 200, kind: "timestamp", date: true, value: (r) => rowTime(r, r.ts, byId.get(r.descriptionId)?.primaryTime) },
    { key: "description", label: t("Type"), width: 200, kind: "primary", value: (r) => byId.get(r.descriptionId)?.title ?? r.descriptionId },
    { key: "summary", label: t("Content"), width: 420, kind: "text", noSort: true, value: (r) => displaySummary(byId.get(r.descriptionId), r.data) || "–" },
    PATH_COLUMN
  ];
}

export function columnsFor(nav: Nav, meta: CaseMeta): Column[] {
  const ds = descriptionsFor(nav, meta);
  if (ds.length === 1 && ds[0].fields.length) return descColumns(ds[0]);
  return genericColumns(meta);
}

/** File-system time fields in words; the field name stays in brackets. */
function fsTimeLabel(field: string): string | null {
  switch (field) {
    case "mtime":
      return t("Modified (mtime)");
    case "atime":
      return t("Accessed (atime)");
    case "ctime":
      return t("Metadata changed (ctime)");
    case "btime":
      return t("Created (btime)");
    default:
      return null;
  }
}

export function timelineColumns(meta: CaseMeta): Column[] {
  const byId = new Map(meta.descriptions.map((d) => [d.id, d]));
  return [
    { key: "ts", label: t("Time"), width: 200, kind: "timestamp", date: true, value: (r) => rowTime(r, r.t ?? r.ts, r.field ?? byId.get(r.descriptionId)?.primaryTime) },
    { key: "field", label: t("Time field"), width: 150, value: (r) => (r.field ? (byId.get(r.descriptionId)?.fields.find((f) => f.name === r.field)?.label ?? fsTimeLabel(r.field) ?? r.field) : "–") },
    { key: "description", label: t("Type"), width: 200, kind: "primary", value: (r) => byId.get(r.descriptionId)?.title ?? r.descriptionId },
    { key: "summary", label: t("Description"), width: 420, kind: "text", noSort: true, value: (r) => displaySummary(byId.get(r.descriptionId), r.data) || "–" },
    PATH_COLUMN
  ];
}

/** Fields in the "Details" tab (name, value) – declaration order, then remaining keys. */
export function detailFields(r: ArtifactRow, d: DescriptionInfo | undefined): Array<[string, string]> {
  const out: Array<[string, string]> = [];
  const seen = new Set<string>();
  for (const f of d?.fields ?? []) {
    seen.add(f.name);
    const raw = r.data[f.name];
    const v = fieldValue(f.type, raw);
    // Durations, sizes and source markup readable; the value as stored is in the "Raw data" tab.
    if (v !== "–") out.push([f.label ?? readableLabel(f.name), readableValue(f.name, raw) ?? (f.type === "blob" ? null : readableStructured(f.name, raw)) ?? v]);
  }
  for (const [k, v] of Object.entries(r.data)) {
    if (!seen.has(k) && v !== null && v !== undefined && v !== "") out.push([readableLabel(k), readableValue(k, v) ?? readableStructured(k, v) ?? fieldValue(undefined, v)]);
  }
  return out;
}

export type MessageDirection = "outgoing" | "incoming" | "unknown";

/** Direction of a message (`views.chat.direction`, typical values/booleans). Empty or unknown
 *  values stay "unknown" – not silently "incoming". */
export function messageDirection(v: unknown): MessageDirection {
  if (v === true || v === 1) return "outgoing";
  if (v === false || v === 0) return "incoming";
  if (typeof v === "string") {
    const s = v.trim().toLowerCase();
    // Draft, outbox, failed and queued (Android SMS/MMS boxes) are messages of the owner too.
    if (["outgoing", "out", "sent", "ausgehend", "1", "true", "from_me", "draft", "outbox", "failed", "queued"].includes(s)) return "outgoing";
    if (["incoming", "in", "received", "eingehend", "0", "false", "to_me"].includes(s)) return "incoming";
  }
  return "unknown";
}

/** Maturity of a description file; getter so the display follows the current language. */
export const STATUS_LABEL: Record<string, string> = {
  get seed() {
    return t("Seed – not verified against real data");
  },
  get tested() {
    return t("tested");
  },
  get verified() {
    return t("verified");
  },
  get draft() {
    return t("draft");
  }
};

/** Group and category names come from the server in German (`flown6-query/src/catalog.rs`); translated here into the
 *  display language. Description file titles and field names stay as the catalog delivers them. */
export function localizeMeta(meta: CaseMeta): CaseMeta {
  return {
    ...meta,
    groups: meta.groups.map((g) => ({ ...g, label: t(g.label), categories: g.categories.map((c) => ({ ...c, label: t(c.label) })) })),
    descriptions: meta.descriptions.map((d) => ({ ...d, categoryLabel: t(d.categoryLabel) }))
  };
}

/** State a deleted record comes from: `main` (file without WAL), `walN` (N-th commit) or
 *  `carved` (intact cell in the file's unallocated space, ADR 0025). For deleted files `file-<stand>`
 *  (ADR 0026), including the carved `file-carved` and `file-carved-fragment` (ADR 0028). */
export function recoveredFrom(r: Pick<ArtifactRow, "sourceRef">): string | null {
  const m = /^recovered:([^:]+):/.exec(r.sourceRef);
  if (!m) return null;
  if (m[1] === "main") return t("main file without WAL");
  if (m[1] === "carved") return t("unallocated space of the file");
  // Carved files (ADR 0028): found in the disk's unallocated space, without a directory entry.
  if (m[1] === "file-carved") return t("carving in unallocated space");
  if (m[1] === "file-carved-fragment") return t("carving in unallocated space, incomplete");
  // Deleted files from NTFS journals and shadow copies (ADR 0028).
  if (m[1] === "file-usn") return t("NTFS change journal ($UsnJrnl)");
  if (m[1] === "file-i30") return t("NTFS directory index ($I30)");
  if (m[1] === "file-logfile") return t("NTFS log ($LogFile)");
  // Slack of allocated MFT entries: remains of earlier attributes, e.g. a formerly resident data stream (ADR 0037).
  if (m[1] === "file-mft-slack") return t("MFT record slack");
  if (m[1].startsWith("file-vss-")) return t("shadow copy {n}", { n: m[1].slice(9) });
  return m[1].startsWith("wal") ? t("WAL commit {n}", { n: m[1].slice(3) }) : m[1];
}

export function deletedLabel(r: Pick<ArtifactRow, "sourceRef">): string {
  const from = recoveredFrom(r);
  return from ? t("Deleted – recovered from an earlier state ({from})", { from }) : t("Deleted");
}

/** Marking of deleted records (Q3) for `DataTable.rowMark`: only tooltip and `data-deleted`,
 * no colour highlighting. */
export const deletedRowMark = (r: ArtifactRow) => (r.deleted ? { title: deletedLabel(r), deleted: true } : null);

/** Kind and effect of a list (list matching, ADR 0019). */
export const KIND_LABEL = (k: ListKind) => (k === "keyword" ? t("Keyword list") : k === "pdq" ? t("Known images (PDQ)") : t("Hash list"));
export const POLICY_LABEL = (p: ListPolicy) => (p === "known" ? t("Known (can be hidden)") : p === "block" ? t("Block") : t("Highlight"));

/** Own importer (ADR 0089): package `custom.…` (`<platform>/custom.x/<name>`). */
export function isOwnImporter(id: string): boolean {
  return (id.split("/")[1] ?? "").startsWith("custom.");
}
