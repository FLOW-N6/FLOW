// Request parameters → SQL for the sql.js adapter. Mirrors crates/flown6-query/src/query.rs;
// always change both places (scripts/compare.mjs compares the results).
//
// Two deliberate differences from Rust that do not change the result:
// - sql.js has no FTS5; search runs on an in-memory FTS4 table
//   `wb_fts` (unicode61, remove_diacritics=1) with equivalent query syntax.
// - Milliseconds are bound as `CAST(? AS INTEGER) * 1000000` because JS numbers cannot
//   represent nanoseconds exactly.

import type { CaseMeta, DescriptionInfo } from "./types";
// With extension: scripts/adapter-check.ts runs this file without a bundler.
import { callDirection, callOutcome } from "../calls.ts";
import { contactName, durationOf } from "../fields.ts";

export type Params = Record<string, string>;
export type Bind = string | number | null;
export type Sql = { clauses: string[]; values: Bind[] };

const newSql = (): Sql => ({ clauses: [], values: [] });
const push = (w: Sql, clause: string, values: Bind[] = []) => {
  w.clauses.push(clause);
  w.values.push(...values);
};
export const sqlOf = (w: Sql) => (w.clauses.length ? w.clauses.join(" AND ") : "1=1");

/** Records whose source file row was lost through damage to the case file (ADR 0065) get one marked
 *  placeholder per lost file, in memory, so that no view drops them. Like
 *  `flown6_case::derived::keep_without_source`; needs the schema 12 columns. */
export const KEEP_WITHOUT_SOURCE = `UPDATE media SET source_file_id = NULL WHERE source_file_id NOT IN (SELECT id FROM source_files);
INSERT INTO source_files(id, path, size, sha256, md5, hash_note)
  SELECT l.id, '[source file unknown]/' || l.id || CASE WHEN EXISTS (SELECT 1 FROM source_files x WHERE x.path = '[source file unknown]/' || l.id) THEN '.2' ELSE '' END,
    0, '', '', 'source file unknown: its entry was lost through damage to the case file'
  FROM (SELECT DISTINCT source_file_id AS id FROM artifacts WHERE typeof(source_file_id) = 'integer' AND source_file_id NOT IN (SELECT id FROM source_files)) l
  ORDER BY l.id;`;

export class Catalog {
  readonly descs: DescriptionInfo[];
  private byId = new Map<string, DescriptionInfo>();
  /** The case file has derived structures (schema ≥ 5, ADR 0013). */
  derived = false;
  /** Descriptions with precomputed duplicates (schema ≥ 8); `null`: compute live. */
  dupDescs: Set<string> | null = null;
  /** Duplicate groups (schema ≥ 10, `dup_groups`, ADR 0072). */
  dupGroups = false;
  /** Folder filter (ADR 0069): source file IDs in or below displayed folders (with all
   *  versions, like `CaseIndex::folder_rows` in files.rs); `null` without file index. */
  folderFiles: ((dirs: string[], recursive: boolean) => number[]) | null = null;
  /** The full-text index of the case file folds German spellings (`flown6_fold`); see `ftsQuery`. */
  ftsFold = false;
  constructor(descs: DescriptionInfo[]) {
    this.descs = [...descs].sort((a, b) => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0));
    for (const d of this.descs) this.byId.set(d.id, d);
  }
  get(id: string) {
    return this.byId.get(id);
  }
  idsWhere(f: (d: DescriptionInfo) => boolean) {
    return this.descs.filter(f).map((d) => d.id);
  }
}

/** Paths a `media_ref` value of a record in `sourcePath` may point to, in the order the matching
 *  tries them (exactly, then relative to each ancestor folder; also for the storage alias). Like
 *  `flown6_engine::runner::media_ref_paths`. */
export function mediaRefPaths(sourcePath: string, reference: string): string[] {
  const parts: string[] = [];
  for (const seg of reference.trim().replace(/^file:\/\//, "").split(/[/\\]/)) {
    if (seg === "" || seg === ".") continue;
    if (seg === "..") return [];
    parts.push(seg);
  }
  if (!parts.length) return [];
  const norm = parts.join("/");
  const alias = norm.startsWith("data/user/0/")
    ? `data/data/${norm.slice(12)}`
    : norm.startsWith("storage/emulated/")
      ? `data/media/${norm.slice(17)}`
      : norm.startsWith("sdcard/")
        ? `data/media/0/${norm.slice(7)}`
        : norm.startsWith("var/")
          ? `private/var/${norm.slice(4)}`
          : null;
  const out: string[] = [];
  for (const n of alias === null ? [norm] : [norm, alias]) {
    out.push(n);
    let anc = sourcePath;
    for (let i = anc.lastIndexOf("/"); i >= 0; i = anc.lastIndexOf("/")) {
      anc = anc.slice(0, i);
      out.push(`${anc}/${n}`);
    }
  }
  return out;
}

export const jpath = (field: string) => `$."${field.replace(/"/g, '\\"')}"`;

export function likeValue(s: string): string {
  return `%${s.replace(/\\/g, "\\\\").replace(/%/g, "\\%").replace(/_/g, "\\_")}%`;
}

/** The two forms of a text as the sql.js export indexes a folding case (columns `data` and
 *  `folded` of `wb_fts`; `unicode61` with `remove_diacritics=1` lower-cases and removes the other
 *  diacritics): ß → ss, and additionally the umlauts written out (ä → ae, also as a + combining
 *  diaeresis). Like the two tokens `flown6_fold` makes of a word (crates/flown6-case/src/fold.rs). */
export function exportForms(text: string): [string, string] {
  const s = text.replace(/[ßẞ]/g, "ss");
  const e = s.replace(/([aouAOU])\u0308/g, "$1e").replace(/[äöüÄÖÜ]/g, (c) => UMLAUTS[c] ?? c);
  return [s, e];
}
const UMLAUTS: Record<string, string> = { ä: "ae", ö: "oe", ü: "ue", Ä: "Ae", Ö: "Oe", Ü: "Ue" };

/** Like `query::fts_query`, but in FTS4 syntax: prefix star inside the phrase. `fold`: the case's
 *  full-text index folds German spellings (tokenizer `flown6_fold`); `wb_fts` then holds each
 *  record twice (column `data` with ß → ss, column `folded` with the umlauts written out too,
 *  `exportForms` in src/fold.ts) and a word with ß or an umlaut is looked for in both forms:
 *  `("grusse*" OR "gruesse*")` – what the tokenizer does on the query side. */
export function ftsQuery(q: string, fold = false): string | null {
  const phrase = (t: string) => `"${t.replace(/"/g, '""')}*"`;
  const parts = q
    // Control characters separate like whitespace (a NUL would break the phrase), as in query.rs;
    // words without a letter or digit (Rust `is_alphanumeric`) are dropped. Same rule as
    // `search.ts`, which the viewer uses to tell an unsearchable search (decision R4).
    .split(/[\s\p{Cc}]+/u)
    .filter((t) => t && /[\p{Alphabetic}\p{N}]/u.test(t))
    .map((t) => {
      if (!fold) return phrase(t);
      const [s, e] = exportForms(t);
      return s === e ? phrase(s) : `(${phrase(s)} OR ${phrase(e)})`;
    });
  return parts.length ? parts.join(" ") : null;
}

export const FTS_SUBQUERY = "SELECT docid FROM wb_fts WHERE wb_fts MATCH ?";

/** Deleted (Q3): recovered from an earlier state (ADR 0016); like `query::DELETED`. */
export const DELETED = "(substr(a.source_ref, 1, 10) = 'recovered:')";
/** Carved file (ADR 0028), complete or fragment; like `query::CARVED`. Rows from the unallocated
 *  area of an SQLite file (`recovered:carved:…`, ADR 0025) are not included. */
export const CARVED = "(substr(a.source_ref, 1, 22) = 'recovered:file-carved:' OR substr(a.source_ref, 1, 31) = 'recovered:file-carved-fragment:')";
/** Incomplete carved file; like `query::CARVED_FRAGMENT`. */
export const CARVED_FRAGMENT = "(substr(a.source_ref, 1, 31) = 'recovered:file-carved-fragment:')";
/** Collapse duplicates (`dedupe=1`, default in the viewer); like `query::DEDUPE` (schema 8,
 *  precomputed) or `query::DEDUPE_LIVE` (older case files). */
export const DEDUPE = "NOT EXISTS (SELECT 1 FROM duplicates dup WHERE dup.artifact_id = a.id)";
/** Timeline with duplicate groups: copies of a file keep their own times; like `query::DEDUPE_EVENTS`. */
export const DEDUPE_EVENTS = "NOT EXISTS (SELECT 1 FROM dup_groups dup WHERE dup.artifact_id = a.id AND dup.ord > 0 AND dup.by_hash = 0)";
export const DEDUPE_LIVE =
  "a.id IN (SELECT min((substr(d.source_ref, 1, 10) = 'recovered:') * 1000000000000 + d.id) % 1000000000000 FROM artifacts d GROUP BY d.description_id, d.data)";

export const placeholders = (n: number) => new Array(n).fill("?").join(",");

function inList(expr: string, ids: string[]): [string, Bind[]] {
  return ids.length ? [`${expr} IN (${placeholders(ids.length)})`, ids] : ["0", []];
}

const get = (p: Params, k: string) => {
  const v = p[k]?.trim();
  return v ? v : null;
};
// Numbers like `str::parse` in Rust: decimal notation only. `Number()` would also accept "" (= 0), " 5" and
// "0x10"; then the two adapters would diverge.
const INT = /^[+-]?\d+$/;
const FLOAT = /^[+-]?(\d+\.?\d*|\.\d+)([eE][+-]?\d+)?$/;
/** Like `v.parse::<i64>().ok()`; values beyond 2^53 count as unreadable. */
export function parseInt64(v: string | null | undefined): number | null {
  if (v === null || v === undefined || !INT.test(v)) return null;
  const n = Number(v);
  return Number.isSafeInteger(n) ? n : null;
}
/** Like `v.parse::<f64>().ok().filter(|v| v.is_finite())`. */
export function parseFloat64(v: string | null | undefined): number | null {
  if (v === null || v === undefined || !FLOAT.test(v)) return null;
  const n = Number(v);
  return Number.isFinite(n) ? n : null;
}
const ms = (p: Params, k: string) => {
  const n = parseFloat64(get(p, k));
  return n === null ? null : Math.floor(n);
};
const NS = "(CAST(? AS INTEGER) * 1000000)";

/** Millisecond parameters (`from`, `to`). */
export const paramMs = ms;
/** `from` or `to` is set. */
export const hasRange = (p: Params) => ms(p, "from") !== null || ms(p, "to") !== null;
export const getParam = get;

// The HTML export is a frozen read-only core (ADR 0081): it answers the queries listed here exactly
// like the server and does not follow every new server feature. `scripts/export-freeze-check.mjs`
// (npm run check) fails when the server reads a query key or the adapter gets a required method that
// is not classified below.

/** Query keys the server understands and the HTML export does not: the export refuses a query that
 *  sets one ({@link ExportUnsupportedError}) instead of silently returning unfiltered rows. */
export const SERVER_ONLY_QUERY_KEYS = ["enriched"] as const;

/** Keys the server reads for one endpoint only; the sql.js adapter gets them as method arguments. */
export const ENDPOINT_QUERY_KEYS = ["after", "around", "at", "bbox", "before", "cell", "columns", "cross", "deleteComments", "format", "id", "key", "keys", "labels", "mode", "parent", "tag", "target"] as const;

/** Required methods of DataAdapter, i.e. what the HTML export implements (or refuses as read-only).
 *  New server features are optional methods (`name?(`) and stay out of the export. */
export const EXPORT_CORE_METHODS = [
  "meta", "tree", "artifacts", "histogram", "values", "artifact", "recordByKey", "duplicates",
  "threads", "thread", "messages", "attachments", "locations", "events", "lanes", "timeline",
  "tags", "createTag", "deleteTag", "setTag", "notes", "addNote", "addNotes", "deleteNote", "setBookmark",
  "unblur", "setUnblur", "reports", "createReport", "deleteReport", "reportUrl", "activity",
  "files", "fileVersions", "folderCounts", "fileContentUrl", "relations", "relationEvidence",
  "relationCuration", "curateRelation", "lists", "createList", "updateList", "deleteList",
  "replaceListEntries", "matchList", "listMatches", "similarity", "computeSimilarity", "copies",
  "stackCounts", "downloadCsv", "mediaUrl", "thumbUrl", "frameUrl"
] as const;

/** A query uses a server feature that the frozen HTML export does not have. */
export class ExportUnsupportedError extends Error {
  readonly key: string;
  constructor(key: string) {
    super(`The filter “${key}” is not available in the HTML export; open the case in FLOW Explore.`);
    this.key = key;
    this.name = "ExportUnsupportedError";
  }
}

/** Throws if the query sets a server-only key (empty values do not filter and are fine). */
export function assertExportQuery(p: Params | null | undefined): void {
  if (!p) return;
  for (const k of SERVER_ONLY_QUERY_KEYS) if (get(p, k) !== null) throw new ExportUnsupportedError(k);
}

export function scopeIds(p: Params, cat: Catalog): string[] | null {
  const d = get(p, "description");
  if (d) return [d];
  const list = get(p, "descriptions");
  if (list) return list.split(",").map((s) => s.trim()).filter(Boolean);
  const c = get(p, "category");
  if (c && c !== "all") return cat.idsWhere((x) => x.category === c && !x.hidden);
  const g = get(p, "group");
  if (g && g !== "all") return cat.idsWhere((x) => x.group === g && !x.hidden);
  return null;
}

export type Opts = { scope: boolean; range: boolean; columns: boolean; events: boolean };
export const ALL: Opts = { scope: true, range: true, columns: true, events: false };

/** Comma list of IDs; like `query::ids` in Rust (anything that is not an integer is dropped – including ""). */
const intIds = (list: string) =>
  list
    .split(",")
    .map((s) => parseInt64(s.trim()))
    .filter((n): n is number => n !== null);

type AnnotationClause = (table: string, alias: string, cond: string | null, neg: boolean) => string;

function annotations(w: Sql, p: Params, clause: AnnotationClause) {
  const tagIds = intIds(get(p, "tags") ?? "");
  const mode = get(p, "tagMode");
  const withIds = `tl.tag_id IN (${placeholders(tagIds.length)})`;
  if (mode === "any") push(w, clause("notes.tag_links", "tl", null, false));
  else if (mode === "none") push(w, clause("notes.tag_links", "tl", null, true));
  else if (mode === "with" && tagIds.length) push(w, clause("notes.tag_links", "tl", withIds, false), tagIds);
  else if (mode === "without" && tagIds.length) push(w, clause("notes.tag_links", "tl", withIds, true), tagIds);
  const cm = get(p, "commentMode");
  if (cm === "any") push(w, clause("notes.notes", "nt", null, false));
  else if (cm === "none") push(w, clause("notes.notes", "nt", null, true));
  // Bookmarks are the tag "Lesezeichen".
  if (get(p, "bookmarked") === "only") push(w, clause("(SELECT l.target FROM notes.tag_links l JOIN notes.tags tg ON tg.id = l.tag_id WHERE tg.name = 'Lesezeichen')", "bm", null, false));
}

/** Tag, comment and bookmark filters on a target, as a set query (`IN`); like `annotation_filters` in query.rs. */
export function annotationFilters(w: Sql, p: Params, target: string) {
  annotations(w, p, (table, alias, cond, neg) => `${target} ${neg ? "NOT " : ""}IN (SELECT ${alias}.target FROM ${table} ${alias}${cond ? ` WHERE ${cond}` : ""})`);
}

/** Like `artifact_annotation_filters` in query.rs: via `record_key`. */
export function artifactAnnotationFilters(w: Sql, p: Params) {
  annotations(
    w,
    p,
    (table, alias, cond, neg) =>
      `a.record_key ${neg ? "NOT " : ""}IN (SELECT substr(${alias}.target, 3) FROM ${table} ${alias} WHERE substr(${alias}.target, 1, 2) = 'r:'${cond ? ` AND ${cond}` : ""})`
  );
}

export function column(key: string): [string, Bind[]] | null {
  const plain: Record<string, string> = {
    id: "a.id",
    ts: "a.ts",
    description: "a.description_id",
    path: "s.path",
    sha256: "s.sha256",
    sourceRef: "a.source_ref",
    error: "a.error",
    summary: "a.data"
  };
  if (plain[key]) return [plain[key], []];
  if (key.startsWith("c.")) {
    const fields = key.slice(2).split("|");
    if (fields.length > 16 || !fields.every((f) => f && !f.includes("\\"))) return null;
    const parts = fields.map(() => "nullif(json_extract(a.data, ?), '')");
    // `coalesce` needs two arguments: one field stands alone.
    return [parts.length === 1 ? parts[0] : `coalesce(${parts.join(", ")})`, fields.map((f) => jpath(f))];
  }
  // `data_field` in query.rs: no backslash in a field name (the server then filters nothing).
  if (key.startsWith("d.") && key.length > 2 && !key.includes("\\")) return ["json_extract(a.data, ?)", [jpath(key.slice(2))]];
  return null;
}

/** `=["a","b"]` → the exact values (at most 200). Same as `parse_values` in the server. */
export function parseValues(v: string): string[] | null {
  if (!v.startsWith("=")) return null;
  try {
    const list: unknown = JSON.parse(v.slice(1));
    return Array.isArray(list) && list.length > 0 && list.length <= 200 && list.every((x) => typeof x === "string") ? (list as string[]) : null;
  } catch {
    return null;
  }
}

/** `#<min>..<max>` → inclusive number range. Same as `parse_numbers` in the server. */
export function parseNumbers(v: string): [number | null, number | null] | null {
  if (!v.startsWith("#")) return null;
  const i = v.indexOf("..");
  if (i < 0) return null;
  const num = (s: string): number | null | undefined => {
    const x = s.trim();
    if (!x) return null;
    const n = Number(x);
    return /^[-+]?(\d+\.?\d*|\.\d+)([eE][-+]?\d+)?$/.test(x) && Number.isFinite(n) ? n : undefined;
  };
  const [a, b] = [num(v.slice(1, i)), num(v.slice(i + 2))];
  if (a === undefined || b === undefined || (a === null && b === null)) return null;
  return [a, b];
}

export function parseRange(v: string): [number, number] | null {
  if (!v.startsWith("@")) return null;
  const i = v.indexOf("..");
  if (i < 0) return null;
  const a = parseFloat64(v.slice(1, i).trim());
  const b = parseFloat64(v.slice(i + 2).trim());
  if (a === null || b === null) return null;
  return [Math.floor(a), Math.ceil(b)];
}

function descriptionMatch(cat: Catalog, needle: string) {
  const n = needle.toLowerCase();
  return cat.idsWhere((d) => d.id.toLowerCase().includes(n) || d.title.toLowerCase().includes(n));
}

/** Like `time::iso_from_ms` in Rust (proleptic Gregorian, UTC). Not `toISOString`: that throws
 *  outside ±8.64e15 ms and writes years outside 0–9999 differently (`+010000-…`). */
export function isoFromMs(ms: number): string {
  const DAY = 86_400_000;
  const days = Math.floor(ms / DAY);
  const rem = ms - days * DAY;
  const z = days + 719_468;
  const era = Math.floor(z / 146_097);
  const doe = z - era * 146_097;
  const yoe = Math.floor((doe - Math.floor(doe / 1460) + Math.floor(doe / 36_524) - Math.floor(doe / 146_096)) / 365);
  const doy = doe - (365 * yoe + Math.floor(yoe / 4) - Math.floor(yoe / 100));
  const mp = Math.floor((5 * doy + 2) / 153);
  const d = doy - Math.floor((153 * mp + 2) / 5) + 1;
  const m = mp < 10 ? mp + 3 : mp - 9;
  const y = yoe + era * 400 + (m <= 2 ? 1 : 0);
  const secs = Math.floor(rem / 1000);
  const pad = (n: number, w: number) => String(n).padStart(w, "0");
  // `{y:04}` in Rust: the sign counts towards the width.
  const year = y < 0 ? `-${pad(-y, 3)}` : pad(y, 4);
  return `${year}-${pad(m, 2)}-${pad(d, 2)}T${pad(Math.floor(secs / 3600), 2)}:${pad(Math.floor(secs / 60) % 60, 2)}:${pad(secs % 60, 2)}.${pad(rem % 1000, 3)}Z`;
}
const iso = isoFromMs;

/** Content filter on the values of a record only, never its field names (decision R2); like
 *  `query::SUMMARY_VALUES` (one `LIKE` parameter). */
export const SUMMARY_VALUES =
  "EXISTS (SELECT 1 FROM json_tree(a.data) jt WHERE jt.atom IS NOT NULL AND " +
  "(CASE jt.type WHEN 'true' THEN 'true' WHEN 'false' THEN 'false' ELSE CAST(jt.atom AS TEXT) END) " +
  "LIKE ? ESCAPE '\\')";

/** Like `query::raw_text_superset`: JSON escapes none of the characters, so the stored text contains the value as is. */
export function rawTextSuperset(value: string): boolean {
  return !/["\\\p{Cc}]/u.test(value);
}

/** `f.summary` like `query::summary_filter` (the export has no content index). */
function summaryFilter(w: Sql, value: string) {
  const like = likeValue(value);
  if (rawTextSuperset(value)) push(w, `CAST(a.data AS TEXT) LIKE ? ESCAPE '\\' AND ${SUMMARY_VALUES}`, [like, like]);
  else push(w, SUMMARY_VALUES, [like]);
}

function columnFilter(w: Sql, cat: Catalog, key: string, raw: string, events: boolean) {
  const value = raw.trim();
  if (!value || (events && key === "ts")) return;
  const r = parseRange(value);
  if (r) {
    if (key === "ts") {
      push(w, `(a.ts >= ${NS} AND a.ts < ${NS})`, r);
      return;
    }
    if (key.startsWith("d.") && !key.includes("\\")) {
      const jp = jpath(key.slice(2));
      push(w, "(json_extract(a.data, ?) >= ? AND json_extract(a.data, ?) < ?)", [jp, iso(r[0]), jp, iso(r[1])]);
      return;
    }
  }
  if (key === "ts") return;
  if (key === "description") {
    const [c, v] = inList("a.description_id", descriptionMatch(cat, value));
    push(w, c, v);
    return;
  }
  if (key === "summary") {
    summaryFilter(w, value);
    return;
  }
  const col = column(key);
  const list = key !== "summary" && col ? parseValues(value) : null;
  if (list && col) {
    const named = list.filter((s) => s !== "");
    const parts: string[] = [];
    const all: Bind[] = [];
    if (named.length) {
      parts.push(`CAST(${col[0]} AS TEXT) IN (${named.map(() => "?").join(",")})`);
      all.push(...col[1], ...named);
    }
    if (named.length < list.length) {
      parts.push(`${col[0]} IS NULL OR CAST(${col[0]} AS TEXT) = ''`);
      all.push(...col[1], ...col[1]);
    }
    push(w, `(${parts.join(" OR ")})`, all);
    return;
  }
  const nums = key !== "summary" && col ? parseNumbers(value) : null;
  if (nums && col) {
    const parts: string[] = [];
    const all: Bind[] = [];
    ([[">=", nums[0]], ["<=", nums[1]]] as const).forEach(([op, n]) => {
      if (n === null) return;
      parts.push(`CAST(${col[0]} AS REAL) ${op} ?`);
      all.push(...col[1], n);
    });
    parts.push(`typeof(${col[0]}) IN ('integer', 'real')`);
    all.push(...col[1]);
    push(w, `(${parts.join(" AND ")})`, all);
    return;
  }
  if (col) push(w, `CAST(${col[0]} AS TEXT) LIKE ? ESCAPE '\\'`, [...col[1], likeValue(value)]);
  // Field that cannot exist: nothing matches (instead of silently skipping the filter), as in query.rs.
  else if (key.startsWith("d.") && key.length > 2) push(w, "0");
}

const sortedKeys = (p: Params) => Object.keys(p).filter((k) => k.startsWith("f.")).sort();

/** List matching (ADR 0019), like `list_filters` in query.rs: lists, highlight only, known. */
export function listFilters(w: Sql, p: Params) {
  const hits = (cond: string, neg: boolean) => `a.record_key ${neg ? "NOT " : ""}IN (SELECT lh.record_key FROM notes.list_hits lh${cond})`;
  const byPolicy = (policy: string) => ` JOIN notes.lists ll ON ll.id = lh.list_id WHERE ll.policy = '${policy}'`;
  const ids = intIds(get(p, "lists") ?? "");
  if (ids.length) {
    const cond = ` WHERE lh.list_id IN (${placeholders(ids.length)})`;
    push(w, hits(cond, get(p, "listMode") === "without"), ids);
  }
  if (get(p, "alerts") === "only") push(w, hits(byPolicy("alert"), false));
  const known = get(p, "known");
  if (known === "exclude") push(w, hits(byPolicy("known"), true));
  else if (known === "only") push(w, hits(byPolicy("known"), false));
}

/** File kinds of the subcategories of "Media" and "Documents"; like `query::MEDIA_KINDS`/`DOCUMENT_KINDS`. */
export const MEDIA_KINDS = ["images", "video", "audio", "media-other"] as const;
export const DOCUMENT_KINDS = ["word", "excel", "powerpoint", "writer", "calc", "impress", "pdf", "text", "documents-other"] as const;

/** File kind of a medium from its MIME type (`media km`); like `query::KIND_EXPR`. */
export const KIND_EXPR =
  "(CASE " +
  "WHEN km.mime LIKE 'image/%' THEN 'images' " +
  "WHEN km.mime LIKE 'video/%' THEN 'video' " +
  "WHEN km.mime LIKE 'audio/%' THEN 'audio' " +
  "WHEN km.mime = 'application/pdf' THEN 'pdf' " +
  "WHEN km.mime IN ('application/msword', 'application/vnd.openxmlformats-officedocument.wordprocessingml.document', 'application/rtf') THEN 'word' " +
  "WHEN km.mime IN ('application/vnd.ms-excel', 'application/vnd.openxmlformats-officedocument.spreadsheetml.sheet') THEN 'excel' " +
  "WHEN km.mime IN ('application/vnd.ms-powerpoint', 'application/vnd.openxmlformats-officedocument.presentationml.presentation') THEN 'powerpoint' " +
  "WHEN km.mime = 'application/vnd.oasis.opendocument.text' THEN 'writer' " +
  "WHEN km.mime = 'application/vnd.oasis.opendocument.spreadsheet' THEN 'calc' " +
  "WHEN km.mime = 'application/vnd.oasis.opendocument.presentation' THEN 'impress' " +
  "WHEN km.mime LIKE 'text/%' THEN 'text' " +
  "WHEN km.mime LIKE 'application/vnd.apple.%' THEN 'documents-other' " +
  "ELSE 'media-other' END)";

const NO_MEDIA = "NOT EXISTS (SELECT 1 FROM artifact_media kam WHERE kam.artifact_id = a.id)";

/** Condition for `kind=<list>`; like `query::kind_clause`. `null` without a known key. */
export function kindClause(list: string, cat: Catalog): [string, Bind[]] | null {
  const wanted = list.split(",").map((k) => k.trim()).filter(Boolean);
  const kinds = [...MEDIA_KINDS, ...DOCUMENT_KINDS].filter((k) => wanted.includes(k));
  const parts: string[] = [];
  const values: Bind[] = [];
  if (kinds.length) {
    parts.push(`a.id IN (SELECT kam.artifact_id FROM artifact_media kam JOIN media km ON km.sha256 = kam.media_sha256 WHERE ${KIND_EXPR} IN (${placeholders(kinds.length)}))`);
    values.push(...kinds);
  }
  for (const [kind, category] of [
    ["media-other", "media"],
    ["documents-other", "documents"]
  ]) {
    if (!wanted.includes(kind)) continue;
    const [c, v] = inList("a.description_id", cat.idsWhere((d) => d.category === category));
    parts.push(`(${c} AND ${NO_MEDIA})`);
    values.push(...v);
  }
  if (wanted.includes("notes")) {
    const [c, v] = inList("a.description_id", cat.idsWhere((d) => d.category === "notes"));
    parts.push(c);
    values.push(...v);
  }
  return parts.length ? [`(${parts.join(" OR ")})`, values] : null;
}

/** Parameters of the folder filter (ADR 0069); like `folders::params`. */
export function folderParams(p: Params): { dirs: string[]; include: boolean; recursive: boolean } | null {
  const raw = get(p, "folders");
  if (!raw) return null;
  let list: string[];
  try {
    const v = JSON.parse(raw);
    list = Array.isArray(v) ? v.map(String) : [raw];
  } catch {
    list = [raw];
  }
  const dirs = [...new Set(list.map((d) => d.replace(/^\/+|\/+$/g, "")))].sort();
  if (!dirs.length) return null;
  return { dirs, include: get(p, "foldersMode") !== "exclude", recursive: get(p, "foldersRecursive") !== "0" };
}

/** Folder filter (ADR 0069) on the source file. `file`: expression of the source file ID. Same
 *  result as `folders::push_clause` (the server goes via ID ranges of the records). */
function folderFilter(w: Sql, p: Params, cat: Catalog, file: string) {
  const f = folderParams(p);
  if (!f) return;
  // The root covers every file.
  if (f.recursive && f.dirs.includes("")) {
    if (!f.include) push(w, "0");
    return;
  }
  const ids = cat.folderFiles ? cat.folderFiles(f.dirs, f.recursive) : [];
  const list = ids.map((x) => String(Math.trunc(x))).join(",");
  if (f.include) push(w, ids.length ? `${file} IN (${list})` : "0");
  else if (ids.length) push(w, `(${file} IS NULL OR ${file} NOT IN (${list}))`);
}

export function artifactWhere(p: Params, cat: Catalog, o: Opts): Sql {
  const w = newSql();
  // Clauses that hold for a whole duplicate group; like `same_in_group` in query.rs.
  const sameInGroup: string[] = [];
  if (o.scope) {
    const scope = scopeIds(p, cat);
    if (scope) {
      const [c, v] = inList("a.description_id", scope);
      sameInGroup.push(c);
      push(w, c, v);
    }
  }
  const q = get(p, "q");
  const fts = q ? ftsQuery(q, cat.ftsFold) : null;
  if (fts) push(w, `a.id IN (${FTS_SUBQUERY})`, [fts]);
  // Only these rows (export of a selection); like `ids` in query.rs.
  const idList = get(p, "ids");
  if (idList !== null) {
    const ids = idList.split(",").map((x) => x.trim()).filter((x) => /^-?\d+$/.test(x));
    push(w, ids.length ? `a.id IN (${ids.join(",")})` : "0");
  }
  if (get(p, "errors") === "only") push(w, "a.error IS NOT NULL");
  const del = get(p, "deleted");
  if (del === "only") push(w, DELETED);
  else if (del === "exclude") push(w, `NOT ${DELETED}`);
  const carved = get(p, "carved");
  if (carved === "only") push(w, CARVED);
  else if (carved === "exclude") push(w, `NOT ${CARVED}`);
  else if (carved === "nofragments") push(w, `NOT ${CARVED_FRAGMENT}`);
  if (get(p, "dedupe") === "1") {
    if (!cat.dupDescs) push(w, DEDUPE_LIVE);
    else {
      // Only if the scope has duplicates; as in query.rs.
      const scope = o.scope ? scopeIds(p, cat) : null;
      const set = cat.dupDescs;
      if (scope ? scope.some((d) => set.has(d)) : set.size > 0) push(w, o.events && cat.dupGroups ? DEDUPE_EVENTS : DEDUPE);
    }
  }
  const sources = (get(p, "sources") ?? "").split(",").map((x) => x.trim()).filter(Boolean);
  if (sources.length) {
    const c = `(${sources.map(() => "(s.path >= ? AND s.path < ?)").join(" OR ")})`;
    sameInGroup.push(c);
    push(w, c, sources.flatMap((n) => [`${n}/`, `${n}0`]));
  }
  folderFilter(w, p, cat, "a.source_file_id");
  if (get(p, "timed") === "1") push(w, "a.ts IS NOT NULL");
  if (get(p, "hasMedia") === "1") push(w, "EXISTS (SELECT 1 FROM artifact_media am WHERE am.artifact_id = a.id)");
  const kind = get(p, "kind");
  if (kind) {
    const k = kindClause(kind, cat);
    if (k) {
      sameInGroup.push(k[0]);
      push(w, k[0], k[1]);
    }
    else push(w, "0");
  }
  const t = get(p, "thread");
  if (t) {
    const i = t.indexOf("|");
    const [d, thread] = i < 0 ? [t, ""] : [t.slice(0, i), t.slice(i + 1)];
    const chat = cat.get(d)?.views?.chat;
    if (chat && cat.derived)
      push(w, "a.id IN (SELECT tm.artifact_id FROM thread_messages tm JOIN threads th ON th.id = tm.thread_id WHERE th.description_id = ? AND th.thread = ?)", [d, thread]);
    else if (chat) push(w, "a.description_id = ? AND coalesce(CAST(json_extract(a.data, ?) AS TEXT), '') = ?", [d, jpath(chat.thread), thread]);
    else push(w, "0");
  }
  if (o.range) {
    const from = ms(p, "from");
    if (from !== null) push(w, `a.ts >= ${NS}`, [from]);
    const to = ms(p, "to");
    if (to !== null) push(w, `a.ts < ${NS}`, [to]);
  }
  artifactAnnotationFilters(w, p);
  listFilters(w, p);
  if (o.columns) for (const k of sortedKeys(p)) columnFilter(w, cat, k.slice(2), p[k], o.events);
  // Last: the clause repeats all other filters for the other views of the same file.
  if (get(p, "fileOnce") === "1" && o.scope && scopeIds(p, cat) === null) {
    const f = fileOnce(w, cat);
    if (f) push(w, f[0], f[1]);
  }
  if (!o.events && cat.dupGroups) dedupePerFilter(w, sameInGroup);
  return w;
}

/** "Merge duplicates" with filters (ADR 0072): the best-ranked record of a group that matches
 *  stays, also among the other views of a file (`fileOnce`); like `dedupe_per_filter` in query.rs. */
function dedupePerFilter(w: Sql, sameInGroup: string[]) {
  const at = w.clauses.indexOf(DEDUPE);
  if (at < 0) return;
  const slices: Array<[number, number]> = [];
  let i = 0;
  for (const c of w.clauses) {
    const n = (c.match(/\?/g) ?? []).length;
    slices.push([i, n]);
    i += n;
  }
  if (i !== w.values.length) return;
  const others = w.clauses.map((_, k) => k).filter((k) => k !== at && !sameInGroup.includes(w.clauses[k]) && !isFileOnce(w.clauses[k]));
  if (!others.length) return;
  let cond = "";
  const values: Bind[] = [];
  for (const k of others) {
    cond += ` AND (${renameAlias(renameAlias(w.clauses[k], "a", "b"), "s", "bs")})`;
    const [from, n] = slices[k];
    values.push(...w.values.slice(from, from + n));
  }
  const join = refsAlias(cond, "bs") ? " JOIN source_files bs ON bs.id = b.source_file_id" : "";
  const clause = (alias: string) =>
    `NOT EXISTS (SELECT 1 FROM dup_groups dg JOIN dup_groups dgb ON dgb.rep = dg.rep AND dgb.ord < dg.ord JOIN artifacts b ON b.id = dgb.artifact_id${join} WHERE dg.artifact_id = ${alias}.id${cond})`;
  const plain = renameAlias(DEDUPE, "a", "fo");
  const k = w.clauses.findIndex(isFileOnce);
  const pos = k < 0 ? -1 : w.clauses[k].indexOf(plain);
  if (pos >= 0) {
    const c = w.clauses[k];
    w.values.splice(slices[k][0] + (c.slice(0, pos).match(/\?/g) ?? []).length, 0, ...values);
    w.clauses[k] = c.slice(0, pos) + clause("fo") + c.slice(pos + plain.length);
  }
  w.clauses.splice(at, 1);
  w.clauses.push(clause("a"));
  w.values.push(...values);
}

/** The clause of `fileOnce`? Like `is_file_once` in query.rs (the export only builds the live form). */
export const isFileOnce = (c: string) => c.includes("fo.source_ref = a.source_ref");

/** Rank for `fileOnce`; like `file_rank` in query.rs. `null`: the record is not the file itself. */
export const hasDedupe = (w: Sql) => w.clauses.includes(DEDUPE) || w.clauses.includes(DEDUPE_EVENTS);
/** `w` without `DEDUPE` (binds no values); like `query::without_dedupe`. */
export const withoutDedupe = (w: Sql): Sql => ({ clauses: w.clauses.filter((c) => c !== DEDUPE && c !== DEDUPE_EVENTS), values: w.values });

export function fileRank(d: DescriptionInfo): number | null {
  if (d.sourceKind !== "file") return null;
  if ((d.app?.package ?? "") !== "filesystem") return 0;
  if (d.category === "media" || d.category === "documents") return 1;
  return d.category === "filesystem" ? 3 : 2;
}

/** Table alias `from.` → `to.`; like `rename_alias` in query.rs. */
function renameAlias(sql: string, from: string, to: string): string {
  const pat = `${from}.`;
  let out = "";
  let last = 0;
  for (let i = sql.indexOf(pat); i >= 0; i = sql.indexOf(pat, i + pat.length)) {
    const prev = i > 0 ? sql[i - 1] : "";
    if (prev && /[\p{L}\p{N}_.]/u.test(prev)) continue;
    out += sql.slice(last, i) + to + ".";
    last = i + pat.length;
  }
  return out + sql.slice(last);
}

const refsAlias = (sql: string, alias: string) => renameAlias(sql, alias, "\u0000") !== sql;

/** Each file once (`fileOnce=1`); like `file_once` in query.rs. */
export function fileOnce(w: Sql, cat: Catalog): [string, Bind[]] | null {
  const ranked = cat.descs.flatMap((d) => {
    const r = fileRank(d);
    return r === null ? [] : [[d.id, r] as const];
  });
  if (ranked.length < 2) return null;
  const ids = ranked.map(([id]) => id);
  const rank = (alias: string) => `(CASE ${alias}.description_id${ranked.map(([id, r]) => ` WHEN '${id.replace(/'/g, "''")}' THEN ${r}`).join("")} END)`;
  // `+fo.id IN (…)`: search via `segments`, not driven by the ID list (full-text hits) (as in query.rs).
  const others = w.clauses.map(
    (c) => `(${renameAlias(renameAlias(c, "a", "fo"), "s", "fos").replaceAll("+fo.id IN (", "fo.id IN (").replaceAll("fo.id IN (", "+fo.id IN (")})`
  );
  const join = others.some((c) => refsAlias(c, "fos")) ? " JOIN source_files fos ON fos.id = fo.source_file_id" : "";
  const p = placeholders(ids.length);
  const from = cat.derived
    ? `segments fg JOIN artifacts fo ON fo.id BETWEEN fg.min_id AND fg.max_id${join} WHERE fg.description_id IN (${p}) AND fg.source_file_id = a.source_file_id`
    : `artifacts fo${join} WHERE fo.description_id IN (${p}) AND fo.source_file_id = a.source_file_id`;
  const [ra, rf] = [rank("a"), rank("fo")];
  let sql =
    `NOT (a.description_id IN (${p}) AND EXISTS (SELECT 1 FROM ${from} ` +
    `AND fo.source_file_id = a.source_file_id AND fo.source_ref = a.source_ref AND fo.id <> a.id ` +
    `AND (${rf} < ${ra} OR (${rf} = ${ra} AND fo.id < a.id))`;
  for (const c of others) sql += ` AND ${c}`;
  sql += "))";
  return [sql, [...ids, ...ids, ...w.values]];
}

/** Rank per description by displayed title (column "Type"); like `title_rank` in query.rs. */
function titleRank(cat: Catalog): string {
  const ds = cat.descs.map((d) => [d.title.toLowerCase(), d.id] as [string, string]).sort((x, y) => (x[0] < y[0] ? -1 : x[0] > y[0] ? 1 : x[1] < y[1] ? -1 : x[1] > y[1] ? 1 : 0));
  if (!ds.length) return "0";
  return `CASE a.description_id${ds.map(([, id], i) => ` WHEN '${id.replace(/'/g, "''")}' THEN ${i}`).join("")} ELSE ${ds.length} END`;
}

/** Requested sort order: [column, descending]. */
export function sortKey(p: Params): [string, boolean] | null {
  const sort = get(p, "sort");
  if (!sort) return null;
  const i = sort.lastIndexOf(".");
  const [key, d] = i < 0 ? [sort, "asc"] : [sort.slice(0, i), sort.slice(i + 1)];
  // The content column is filter-only (decision R2), like `query::sort_key`.
  return key === "summary" ? null : [key, d.toLowerCase() === "desc"];
}

export function orderBy(p: Params, events: boolean, cat: Catalog): [string, Bind[]] {
  const tie = events ? "e.id DESC, e.field" : "a.id DESC";
  const sk = sortKey(p);
  if (sk) {
    const [key, desc] = sk;
    const dir = desc ? "DESC" : "ASC";
    if (!events && key === "ts" && desc) return [`a.ts DESC, ${tie}`, []];
    // Time ascending mirrors the default order within the timed and the untimed block (like Rust).
    if (!events && key === "ts") return ["a.ts IS NULL, a.ts ASC, a.id ASC", []];
    const col: [string, Bind[]] | null = events && key === "ts" ? ["e.t", []] : events && key === "field" ? [fieldLabelExpr(cat), []] : key === "description" ? [titleRank(cat), []] : column(key);
    if (col) return [`(${col[0]} IS NULL OR ${col[0]} = ''), ${col[0]} COLLATE NOCASE ${dir}, ${tie}`, [...col[1], ...col[1], ...col[1]]];
  }
  // NULL sorts last in descending order anyway; this way the index serves the order.
  return events ? [`e.t DESC, ${tie}`, []] : [`a.ts DESC, ${tie}`, []];
}

/** Sources of a merged case from the meta table; empty for a case of one image. */
export function sourcesFromMeta(meta: Record<string, string>): NonNullable<CaseMeta["sources"]> {
  try {
    const v: unknown = meta.sources ? JSON.parse(meta.sources) : [];
    return Array.isArray(v) ? (v as NonNullable<CaseMeta["sources"]>) : [];
  } catch {
    return [];
  }
}

/** CSV text of a data column, like `cell_text` in the server: `d.<field>`, or the first non-empty
 *  of several fields (`c.a|b`); other columns have no value in the record's data. */
export function csvDataText(data: Record<string, unknown>, key: string): string {
  const s = (v: unknown) => (v === null || v === undefined ? "" : typeof v === "string" ? v : JSON.stringify(v));
  if (key.startsWith("d.")) return s(data[key.slice(2)]);
  if (!key.startsWith("c.")) return "";
  return s(key.slice(2).split("|").map((f) => data[f]).find((v) => v !== null && v !== undefined && v !== ""));
}

/** A number in plain decimal notation (no exponent), like `plain_number` in the server. */
function plainNumber(v: number): string {
  const s = String(v === 0 ? 0 : v);
  const m = /^(-?)(\d)(?:\.(\d+))?e([+-]\d+)$/.exec(s);
  if (!m) return s;
  const digits = m[2]! + (m[3] ?? "");
  const point = 1 + Number(m[4]);
  if (point <= 0) return `${m[1]}0.${"0".repeat(-point)}${digits}`;
  return point >= digits.length ? m[1] + digits.padEnd(point, "0") : `${m[1]}${digits.slice(0, point)}.${digits.slice(point)}`;
}

/** Columns put together from several fields or from the record's media (picture, audio and file
 *  tables, calls, contacts), like `composed_text` in the server: stored values, coordinates not rounded, sizes in
 *  bytes. Both are checked against crates/flown6-view/src/api/csv_composed.json. */
export function csvComposed(key: string, row: { data: Record<string, unknown>; path: string; media: Array<{ mime?: string | null; path?: string | null; size?: number | null }> }): string {
  const num = (k: string) => (typeof row.data[k] === "number" ? (row.data[k] as number) : null);
  const leaf = () => row.path.split("/").pop() ?? "";
  const audio = () => row.media.find((m) => m.mime?.startsWith("audio/")) ?? row.media[0];
  const audioName = () => audio()?.path?.split(/[\\/]/).pop() || leaf();
  const size = (m: { size?: number | null } | undefined) => (m?.size === null || m?.size === undefined ? "" : String(m.size));
  switch (key) {
    case "p.place": {
      const [lat, lon] = [num("latitude"), num("longitude")];
      return lat === null || lon === null ? "" : `${plainNumber(lat)}, ${plainNumber(lon)}`;
    }
    case "p.pixels": {
      const [w, h] = [num("width"), num("height")];
      return w && h ? `${plainNumber(w)} × ${plainNumber(h)}` : "";
    }
    case "p.fileName":
      return (typeof row.data.name === "string" && row.data.name) || leaf();
    case "p.fileSize": {
      const n = num("size");
      return n === null ? size(row.media[0]) : plainNumber(n);
    }
    case "p.audioName":
      return audioName();
    case "p.audioFormat":
      return (/\.([a-z0-9]{1,5})$/i.exec(audioName())?.[1] ?? "").toUpperCase();
    case "p.audioSize":
      return size(audio());
    case "p.callDirection": {
      const dir = callDirection(row.data);
      return [dir === "unknown" ? "" : dir, callOutcome(row.data) ?? ""].filter(Boolean).join(", ");
    }
    case "p.duration": {
      const d = durationOf(row.data);
      return d === null ? "" : plainNumber(d);
    }
    case "p.contactName":
      return contactName(row.data);
    default:
      return "";
  }
}

export function paging(p: Params, defaultLimit: number): [number, number] {
  const offset = Math.max(0, parseInt64(get(p, "offset")) ?? 0);
  const limit = Math.min(5000, Math.max(1, parseInt64(get(p, "limit")) ?? defaultLimit));
  return [offset, limit];
}

// ------------------------------------------------------------------ Conversations

export type ThreadSql = { from: string; fromValues: Bind[]; filter: Sql };
export const THREAD_TARGET = "('t:' || t.d || '|' || t.thread)";
/** Path of the source file of the first message (column "Path in image"). */
export const THREAD_PATH = "(SELECT s.path FROM artifacts x JOIN source_files s ON s.id = x.source_file_id WHERE x.id = t.first_id)";
/** First and last participant in sort order (column "Participants"). */
export const THREAD_PARTICIPANT = "coalesce(min(t.ps, t.pr), t.ps, t.pr)";
export const THREAD_PARTICIPANT_LAST = "coalesce(max(t.ps2, t.pr2), t.ps2, t.pr2)";

/** Column expression „path in image“ of a conversation. */
export const threadPath = (cat: Catalog) => (cat.derived ? "t.path" : THREAD_PATH);

export function threadQuery(p: Params, cat: Catalog, withFilters: boolean): ThreadSql {
  if (cat.derived) return threadQueryDerived(p, cat, withFilters);
  const scope = scopeIds(p, cat);
  const q = withFilters ? get(p, "q") : null;
  const fts = q ? ftsQuery(q, cat.ftsFold) : null;
  const participants = withFilters ? get(p, "f.participants") : null;
  const parts: string[] = [];
  const values: Bind[] = [];
  for (const d of cat.descs) {
    const chat = d.views?.chat;
    if (!chat) continue;
    if (scope && !scope.includes(d.id)) continue;
    let sql =
      "SELECT ? AS d, coalesce(CAST(json_extract(a.data, ?) AS TEXT), '') AS thread, max(a.ts) AS last_ts, count(*) AS n, " +
      "sum((SELECT count(*) FROM artifact_media am WHERE am.artifact_id = a.id)) AS att, min(a.id) AS first_id, ";
    values.push(d.id, jpath(chat.thread));
    if (fts) {
      sql += `max(a.id IN (${FTS_SUBQUERY})) AS hit, `;
      values.push(fts);
    } else sql += "1 AS hit, ";
    // Participants are senders and recipients (like participants() in the adapter).
    if (participants && chat.recipient) {
      sql += "max(CAST(json_extract(a.data, ?) AS TEXT) LIKE ? ESCAPE '\\' OR CAST(json_extract(a.data, ?) AS TEXT) LIKE ? ESCAPE '\\') AS pmatch, ";
      values.push(jpath(chat.sender), likeValue(participants), jpath(chat.recipient), likeValue(participants));
    } else if (participants) {
      sql += "max(CAST(json_extract(a.data, ?) AS TEXT) LIKE ? ESCAPE '\\') AS pmatch, ";
      values.push(jpath(chat.sender), likeValue(participants));
    } else sql += "1 AS pmatch, ";
    // Smallest and largest sender/recipient: sort key of the participants column (the
    // list is sorted; with up to two participants the order is therefore exact).
    sql += "min(CAST(json_extract(a.data, ?) AS TEXT)) AS ps, max(CAST(json_extract(a.data, ?) AS TEXT)) AS ps2, ";
    values.push(jpath(chat.sender), jpath(chat.sender));
    if (chat.recipient) {
      sql += "min(CAST(json_extract(a.data, ?) AS TEXT)) AS pr, max(CAST(json_extract(a.data, ?) AS TEXT)) AS pr2 ";
      values.push(jpath(chat.recipient), jpath(chat.recipient));
    } else sql += "NULL AS pr, NULL AS pr2 ";
    sql += "FROM artifacts a WHERE a.description_id = ? GROUP BY 2";
    values.push(d.id);
    parts.push(sql);
  }
  if (!parts.length) parts.push("SELECT NULL AS d, NULL AS thread, NULL AS last_ts, 0 AS n, 0 AS att, NULL AS first_id, 0 AS hit, 0 AS pmatch, NULL AS ps, NULL AS ps2, NULL AS pr, NULL AS pr2 WHERE 0");
  const w = newSql();
  if (withFilters) {
    if (fts) push(w, "t.hit = 1");
    if (participants) push(w, "t.pmatch = 1");
    threadFilters(w, p, cat);
  }
  return { from: `(${parts.join(" UNION ALL ")}) t`, fromValues: values, filter: w };
}

/** Conversations from the `threads` table (schema 5); like `thread_query_derived` in query.rs. */
function threadQueryDerived(p: Params, cat: Catalog, withFilters: boolean): ThreadSql {
  let inner =
    "SELECT th.id, th.description_id AS d, th.thread, th.last_ts, th.n, th.att, th.first_id, th.path, th.sha256, " +
    "th.ps, th.ps2, th.pr, th.pr2, th.participants FROM threads th";
  let values: Bind[] = [];
  const scope = scopeIds(p, cat);
  if (scope) {
    const [c, v] = inList("th.description_id", scope);
    inner += ` WHERE ${c}`;
    values = v;
  }
  const w = newSql();
  if (withFilters) {
    const q = get(p, "q");
    const fts = q ? ftsQuery(q, cat.ftsFold) : null;
    if (fts) push(w, `t.id IN (SELECT tm.thread_id FROM thread_messages tm WHERE tm.artifact_id IN (${FTS_SUBQUERY}))`, [fts]);
    const v = get(p, "f.participants");
    if (v) push(w, "t.id IN (SELECT tp.thread_id FROM thread_participants tp WHERE tp.name LIKE ? ESCAPE '\\')", [likeValue(v)]);
    threadFilters(w, p, cat);
  }
  return { from: `(${inner}) t`, fromValues: values, filter: w };
}

function threadFilters(w: Sql, p: Params, cat: Catalog) {
  const from = ms(p, "from");
  if (from !== null) push(w, `t.last_ts >= ${NS}`, [from]);
  const to = ms(p, "to");
  if (to !== null) push(w, `t.last_ts < ${NS}`, [to]);
  annotationFilters(w, p, THREAD_TARGET);
  const sources = (get(p, "sources") ?? "").split(",").map((x) => x.trim()).filter(Boolean);
  if (sources.length) {
    const path = threadPath(cat);
    push(w, `(${sources.map(() => `(${path} >= ? AND ${path} < ?)`).join(" OR ")})`, sources.flatMap((n) => [`${n}/`, `${n}0`]));
  }
  // Folder filter (ADR 0069): via the first message of the conversation.
  folderFilter(w, p, cat, "(SELECT fx.source_file_id FROM artifacts fx WHERE fx.id = t.first_id)");
  for (const k of sortedKeys(p)) {
    const value = p[k].trim();
    if (!value) continue;
    if (k === "f.lastActivity") {
      const r = parseRange(value);
      if (r) push(w, `(t.last_ts >= ${NS} AND t.last_ts < ${NS})`, r);
    } else if (k === "f.title") push(w, "t.thread LIKE ? ESCAPE '\\'", [likeValue(value)]);
    else if (k === "f.messageCount") push(w, "CAST(t.n AS TEXT) LIKE ? ESCAPE '\\'", [likeValue(value)]);
    else if (k === "f.attachmentCount") push(w, "CAST(t.att AS TEXT) LIKE ? ESCAPE '\\'", [likeValue(value)]);
    else if (k === "f.description") {
      const [c, v] = inList("t.d", descriptionMatch(cat, value));
      push(w, c, v);
    } else if (k === "f.path") push(w, `${threadPath(cat)} LIKE ? ESCAPE '\\'`, [likeValue(value)]);
  }
}

export function threadOrder(p: Params, cat: Catalog): string {
  const tie = "t.d, t.thread";
  const sort = get(p, "sort");
  if (sort) {
    const i = sort.lastIndexOf(".");
    const [key, d] = i < 0 ? [sort, "asc"] : [sort.slice(0, i), sort.slice(i + 1)];
    const dir = d.toLowerCase() === "desc" ? "DESC" : "ASC";
    if (key === "participants") return `${THREAD_PARTICIPANT} IS NULL, ${THREAD_PARTICIPANT} COLLATE NOCASE ${dir}, ${THREAD_PARTICIPANT_LAST} COLLATE NOCASE ${dir}, ${tie}`;
    const e = ({ lastActivity: "t.last_ts", title: "t.thread", messageCount: "t.n", attachmentCount: "t.att", description: "t.d", path: threadPath(cat) } as Record<string, string>)[key];
    if (e) return `(${e} IS NULL OR ${e} = ''), ${e} COLLATE NOCASE ${dir}, ${tie}`;
  }
  return `t.last_ts DESC, ${tie}`;
}

// ------------------------------------------------------------------ Timeline events

export function eventsUnion(p: Params, cat: Catalog): [string, Bind[]] {
  const scope = scopeIds(p, cat);
  const w = artifactWhere(p, cat, { scope: false, range: false, columns: true, events: true });
  const wsql = sqlOf(w);
  const parts: string[] = [];
  const values: Bind[] = [];
  for (const d of cat.descs) {
    if (scope && !scope.includes(d.id)) continue;
    for (const f of d.timelineFields) {
      if (d.primaryTime === f) {
        parts.push(
          `SELECT a.id AS id, ? AS field, a.ts / 1000000 AS t FROM artifacts a JOIN source_files s ON s.id = a.source_file_id WHERE a.description_id = ? AND a.ts IS NOT NULL AND ${wsql}`
        );
        values.push(f, d.id);
      } else {
        parts.push(
          "SELECT a.id AS id, ? AS field, CAST(round((julianday(json_extract(a.data, ?)) - 2440587.5) * 86400000.0) AS INTEGER) AS t " +
            `FROM artifacts a JOIN source_files s ON s.id = a.source_file_id WHERE a.description_id = ? AND julianday(json_extract(a.data, ?)) IS NOT NULL AND ${wsql}`
        );
        values.push(f, jpath(f), d.id, jpath(f));
      }
      values.push(...w.values);
    }
  }
  if (!parts.length) parts.push("SELECT NULL AS id, NULL AS field, NULL AS t WHERE 0");
  return [`(${parts.join(" UNION ALL ")}) e`, values];
}

/** Displayed label of the time field (column "Time field"); like `field_label_expr` in query.rs. */
export function fieldLabelExpr(cat: Catalog): string {
  const pairs: Array<[string, string]> = [];
  for (const d of cat.descs) {
    for (const f of d.timelineFields) {
      const label = d.fields.find((x) => x.name === f)?.label;
      if (label) pairs.push([`${d.id}|${f}`, label]);
    }
  }
  if (!pairs.length) return "e.field";
  pairs.sort((x, y) => (x[0] < y[0] ? -1 : x[0] > y[0] ? 1 : x[1] < y[1] ? -1 : x[1] > y[1] ? 1 : 0));
  const q = (s: string) => s.replace(/'/g, "''");
  return `(CASE (SELECT x.description_id FROM artifacts x WHERE x.id = e.id) || '|' || e.field${pairs.map(([k, l]) => ` WHEN '${q(k)}' THEN '${q(l)}'`).join("")} ELSE e.field END)`;
}

export function eventsRange(p: Params, cat: Catalog): Sql {
  const w = newSql();
  const from = ms(p, "from");
  if (from !== null) push(w, "e.t >= ?", [from]);
  const to = ms(p, "to");
  if (to !== null) push(w, "e.t < ?", [to]);
  const r = get(p, "f.ts");
  const range = r ? parseRange(r) : null;
  if (range) push(w, "(e.t >= ? AND e.t < ?)", range);
  const f = get(p, "f.field");
  if (f) push(w, `${fieldLabelExpr(cat)} LIKE ? ESCAPE '\\'`, [likeValue(f)]);
  return w;
}

// ------------------------------------------------------------------ Events from `events` (schema 5)

export type EventField = { id: number; descriptionId: string; field: string; label: string; n: number };

/** `sql` uses the table alias `alias` (`a.…`); like `refs` in query.rs. */
export function refs(sql: string, alias: string): boolean {
  const pat = `${alias}.`;
  for (let i = sql.indexOf(pat); i >= 0; i = sql.indexOf(pat, i + 1)) {
    const c = i > 0 ? sql[i - 1] : "";
    if (!c || !/[\p{L}\p{N}_.]/u.test(c)) return true;
  }
  return false;
}

/** Events from the `events` table; like `events_derived` in query.rs. Returns FROM, WHERE, values
 *  and whether filters apply to artifacts (otherwise the query does not need `artifacts`). */
export function eventsDerived(p: Params, cat: Catalog, fields: EventField[], withRange: boolean, withField: boolean, extra = ""): { from: string; where: string; values: Bind[]; simple: boolean } {
  const ev = newSql();
  const scope = scopeIds(p, cat);
  const label = withField ? get(p, "f.field") : null;
  if (scope || label) {
    const l = label?.replace(/[A-Z]/g, (c) => c.toLowerCase()) ?? null;
    const ids = fields.filter((f) => (!scope || scope.includes(f.descriptionId)) && (l === null || f.label.replace(/[A-Z]/g, (c) => c.toLowerCase()).includes(l))).map((f) => f.id);
    if (ids.length) push(ev, `e.f IN (${placeholders(ids.length)})`, ids);
    else push(ev, "0");
  }
  if (withRange) {
    const from = ms(p, "from");
    if (from !== null) push(ev, "e.t >= ?", [from]);
    const to = ms(p, "to");
    if (to !== null) push(ev, "e.t < ?", [to]);
    const r = get(p, "f.ts");
    const range = r ? parseRange(r) : null;
    if (range) push(ev, "(e.t >= ? AND e.t < ?)", range);
  }
  const art = artifactWhere(p, cat, { scope: false, range: false, columns: true, events: true });
  const simple = art.clauses.length === 0;
  const a = `${sqlOf(art)} ${extra}`;
  const from =
    simple && !refs(extra, "a") && !refs(extra, "s")
      ? "events e"
      : refs(a, "s")
        ? "events e JOIN artifacts a ON a.id = e.artifact_id JOIN source_files s ON s.id = a.source_file_id"
        : "events e JOIN artifacts a ON a.id = e.artifact_id";
  const w = newSql();
  w.clauses.push(...ev.clauses, ...art.clauses);
  w.values.push(...ev.values, ...art.values);
  return { from, where: sqlOf(w), values: w.values, simple };
}

/** Label of the time field of an event from `events` (column "Time field"). */
export const EVENT_LABEL = "(SELECT ef.label FROM event_fields ef WHERE ef.id = e.f)";

/** ORDER BY for events from `events`; like `events_order` in query.rs. */
export function eventsOrder(p: Params, cat: Catalog): [string, Bind[]] {
  const tie = "e.artifact_id DESC, e.f";
  const sk = sortKey(p);
  if (sk) {
    const [key, desc] = sk;
    const dir = desc ? "DESC" : "ASC";
    if (key === "ts") return [`e.t ${dir}, ${tie}`, []];
    const col: [string, Bind[]] | null = key === "field" ? [EVENT_LABEL, []] : key === "description" ? [titleRank(cat), []] : column(key);
    if (col) return [`(${col[0]} IS NULL OR ${col[0]} = ''), ${col[0]} COLLATE NOCASE ${dir}, ${tie}`, [...col[1], ...col[1], ...col[1]]];
  }
  return [`e.t DESC, ${tie}`, []];
}
