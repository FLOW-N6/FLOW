// Adapter for the HTML export: the same queries as crates/flown6-view/src/api.rs, but
// against the exported case.db in sql.js (in memory, never written back).
// Notes and tags come from notes.json (embedded) and are read-only.

import initSqlJs, { type Database, type SqlValue } from "sql.js";
import type { ArtifactDetail, ArtifactRow, CaseMeta, FileEntry, FileVersionRow, ListHit, ListInfo, ListMatch, DataAdapter, DescriptionInfo, FilesPage, Group, Histogram, MediaRef, Query, RelCuration, RelRequest, ThreadRow, Unblur } from "./types";
import { skippedFromMeta } from "./types";
import { compareVersion, contentUnknown, legacyDupOrigin, origin, versionOrder, type VersionState } from "../versions";
import { ALL, artifactWhere, assertExportQuery, column, type Bind, Catalog, csvComposed, csvDataText, DELETED, DOCUMENT_KINDS, KIND_EXPR, kindClause, MEDIA_KINDS, type EventField, eventsDerived, eventsOrder, eventsRange, eventsUnion, getParam, hasDedupe, hasRange, isFileOnce, jpath, KEEP_WITHOUT_SOURCE, mediaRefPaths, orderBy, paging, type Params, parseFloat64, parseInt64, placeholders, refs, scopeIds, sourcesFromMeta, sqlOf, threadOrder, threadQuery, type Sql, withoutDedupe, THREAD_TARGET, exportForms } from "./sql";
import { normData, parseJson } from "./json";
import { recordKey, recordKeyNth } from "./recordkey";
import { summary } from "../summary";
import { buildGraph, Builder, cmp, defOf, evidence, EVIDENCE_MAX, view, type Base, type Def, type Graph } from "../relations";
import { t } from "../i18n";
import { isoTime } from "../format";
import { trimHistogram } from "../outliers";

export type ExportNotes = {
  boundCase: string | null;
  /** Case file that old targets `a:<id>` belong to (the Rust side has already rewritten matching ones). */
  legacyCase?: string | null;
  tags: Array<{ id: number; name: string; color: string }>;
  links: Array<{ target: string; tagId: number }>;
  /** `tagId`: tag of the assignment the comment hangs on (ADR 0046); missing in older exports. */
  notes: Array<{ id: number; target: string; text: string; author: string; createdAt: number; tagId?: number | null }>;
  bookmarks: string[];
  /** List matching (ADR 0019): lists without entries, hits as rows. Missing in older exports. */
  lists?: ListInfo[];
  /** [list_id, record_key, value, category, distance] */
  listHits?: Array<[number, string, string, string | null, number | null]>;
  /** [list_id, sha256, value, category, label, distance] */
  listFileHits?: Array<[number, string, string, string | null, string | null, number | null]>;
  /** Curation of relations (ADR 0030); missing in older exports. */
  relations?: RelCuration;
  /** The page carries `links` and `notes` packed (`pack_notes` in crates/flown6-view/src/export.rs);
   *  `notes.json` next to it has them in full. Missing in older exports. */
  packed?: {
    linksByTag: Array<[number, string[]]>;
    texts: string[];
    /** [id, target, index into `texts`, author, createdAt, tagId] */
    notes: Array<[number, string, number, string, number, number | null]>;
  };
};

export type ExportData = {
  format: number;
  caseFile: string;
  caseName: string;
  caseSha256: string;
  descriptions: DescriptionInfo[];
  groups: Group[];
  notes: ExportNotes | null;
  // "damaged": the copy in the media store did not match its SHA-256 and was left out.
  media: Record<string, "file" | "too_large" | "missing" | "blocked" | "damaged">;
  maxMediaBytes: number;
  hashset: { count: number; sources: string[] };
  version: string;
};

/**
 * Address of a copied medium in the export folder (`export_media_name` in
 * `crates/flown6-view/src/export.rs`). The neutral `.bin` extension keeps an evidence file that
 * starts with `<html>` from opening as a live page on `file://`, where `download` is ignored.
 */
const exportMediaUrl = (sha: string): string => `media/${sha}.bin`;

export function exportData(): ExportData | null {
  const el = document.getElementById("flown6-export");
  if (!el?.textContent) return null;
  return JSON.parse(el.textContent) as ExportData;
}

function wasmBinary(): Uint8Array {
  const b64 = document.getElementById("flown6-sqljs-wasm")?.textContent?.trim() ?? "";
  const bin = atob(b64);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i += 1) out[i] = bin.charCodeAt(i);
  return out;
}

const FROM = "artifacts a JOIN source_files s ON s.id = a.source_file_id";
// Annotations hang on the stable `record_key` (`r:<key>`, ADR 0012).
const ARTIFACT_COLS =
  "a.id, a.description_id, a.source_file_id, a.source_ref, a.ts / 1000000, CAST(a.ts AS TEXT), a.data, a.error, s.path, s.sha256, " +
  "(SELECT group_concat(tl.tag_id) FROM notes.tag_links tl WHERE tl.target = 'r:' || a.record_key), " +
  "(SELECT count(*) FROM notes.notes nt WHERE nt.target = 'r:' || a.record_key), " +
  "('r:' || a.record_key) IN (SELECT l.target FROM notes.tag_links l JOIN notes.tags tg ON tg.id = l.tag_id WHERE tg.name = 'Lesezeichen'), " +
  "a.record_key, a.time_raw, " +
  "(SELECT group_concat(DISTINCT lh.list_id) FROM notes.list_hits lh WHERE lh.record_key = a.record_key)";

const toParams = (q: Query): Params => {
  const p: Params = {};
  for (const [k, v] of Object.entries(q)) if (v !== undefined && v !== null && v !== "") p[k] = String(v);
  return p;
};

const intList = (v: SqlValue) =>
  typeof v === "string"
    ? v
        .split(",")
        .map(Number)
        .filter((n) => Number.isInteger(n))
        .sort((a, b) => a - b)
    : [];

const num = (v: SqlValue) => (v === null || v === undefined ? null : Number(v));
/** Text column; NULL (damaged case file) becomes "" as on the server, not the text "null". */
const str = (v: SqlValue) => (v === null || v === undefined ? "" : String(v));

function artifactRow(r: SqlValue[], o: number): ArtifactRow {
  let data: Record<string, unknown>;
  try {
    // Damaged case file: `data` NULL, not JSON or no object → like `normRow` in the HTTP adapter
    // (`{}` or the text under `_raw`); otherwise every view throws when accessing a field.
    data = normData(r[o + 6] === null ? null : parseJson(String(r[o + 6])));
  } catch {
    data = normData(String(r[o + 6]));
  }
  return {
    id: Number(r[o]),
    descriptionId: str(r[o + 1]),
    sourceFileId: Number(r[o + 2]),
    sourceRef: str(r[o + 3]),
    ts: num(r[o + 4]),
    tsNs: r[o + 5] === null ? null : String(r[o + 5]),
    data,
    error: r[o + 7] === null ? null : String(r[o + 7]),
    path: str(r[o + 8]),
    sourceSha256: str(r[o + 9]),
    tags: intList(r[o + 10]),
    comments: Number(r[o + 11]),
    bookmarked: Number(r[o + 12]) === 1,
    deleted: str(r[o + 3]).startsWith("recovered:"),
    recordKey: r[o + 13] === null ? "" : String(r[o + 13]),
    timeRaw: parseTimeRaw(r[o + 14]),
    lists: intList(r[o + 15]),
    media: []
  };
}

function parseTimeRaw(v: SqlValue): Record<string, string | number> | null {
  if (v === null || v === undefined) return null;
  try {
    return parseJson(String(v)) as Record<string, string | number>;
  } catch {
    return null;
  }
}

/** Case files before schema 4: add schema 4 columns in memory, `record_key` as in Rust
 *  (`flown6_case::open_read_only`). The file itself stays unchanged; sql.js works on a copy. */
function upgradeLegacy(db: Database) {
  const cols = (table: string) => {
    const r = db.exec(`PRAGMA table_info(${table})`)[0];
    return new Set((r?.values ?? []).map((v) => String(v[1])));
  };
  // Schema 11 (ADR 0088): raw values, WAL origin, local file-system times – empty in older files.
  if (!cols("artifacts").has("raw_values")) db.run("ALTER TABLE artifacts ADD COLUMN raw_values TEXT; ALTER TABLE artifacts ADD COLUMN origin TEXT;");
  if (!cols("source_files").has("local_times")) db.run("ALTER TABLE source_files ADD COLUMN local_times TEXT;");
  // Schema 12: local field times, fallback time field, millisecond and $FILE_NAME file times, hash notes.
  if (!cols("artifacts").has("ts_field")) db.run("ALTER TABLE artifacts ADD COLUMN local_times TEXT; ALTER TABLE artifacts ADD COLUMN ts_field TEXT;");
  if (!cols("source_files").has("hash_note"))
    db.run(
      ["mtime_ms", "ctime_ms", "atime_ms", "btime_ms", "fn_mtime", "fn_ctime", "fn_atime", "fn_btime", "hashed_bytes"].map((c) => `ALTER TABLE source_files ADD COLUMN ${c} INTEGER;`).join(" ") +
        " ALTER TABLE source_files ADD COLUMN hash_note TEXT;"
    );
  if (cols("artifacts").has("record_key")) return;
  db.run("ALTER TABLE artifacts ADD COLUMN record_key TEXT; ALTER TABLE artifacts ADD COLUMN time_raw TEXT;");
  db.run("ALTER TABLE artifact_media ADD COLUMN match_method TEXT; ALTER TABLE artifact_media ADD COLUMN match_candidates INTEGER;");
  const seen = new Map<string, number>();
  const sel = db.prepare("SELECT a.id, a.description_id, coalesce(s.path, ''), a.source_ref FROM artifacts a LEFT JOIN source_files s ON s.id = a.source_file_id ORDER BY a.id");
  const up = db.prepare("UPDATE artifacts SET record_key = ? WHERE id = ?");
  db.run("BEGIN");
  try {
    while (sel.step()) {
      const [id, d, path, ref] = sel.get();
      const base = recordKey(String(d), String(path), String(ref));
      const n = (seen.get(base) ?? 0) + 1;
      seen.set(base, n);
      up.run([recordKeyNth(base, n), id]);
    }
    db.run("COMMIT");
  } finally {
    sel.free();
    up.free();
  }
  db.run("CREATE INDEX artifacts_record_key ON artifacts(record_key)");
}

export async function loadCaseBytes(file: string): Promise<Uint8Array> {
  const res = await fetch(file);
  if (!res.ok) throw new Error(`${file}: HTTP ${res.status}`);
  return new Uint8Array(await res.arrayBuffer());
}

/** Methods whose argument at the given position is a query (filters of the list views). */
const QUERY_ARG: Record<string, number> = {
  tree: 0, artifacts: 0, histogram: 0, values: 0, threads: 0, locations: 0, events: 0, lanes: 0, timeline: 0,
  stackCounts: 0, downloadCsv: 0, relations: 0, relationEvidence: 0, folderCounts: 1
};

/** Frozen read-only core (ADR 0081): a query with a server-only filter fails visibly. */
function refuseServerOnly(a: DataAdapter): DataAdapter {
  for (const [name, pos] of Object.entries(QUERY_ARG)) {
    const f = (a as unknown as Record<string, (...args: unknown[]) => unknown>)[name];
    if (typeof f !== "function") continue;
    (a as unknown as Record<string, unknown>)[name] = function (this: unknown, ...args: unknown[]) {
      try {
        assertExportQuery(args[pos] as Params);
      } catch (e) {
        return Promise.reject(e);
      }
      return f.apply(this, args);
    };
  }
  return a;
}

export async function sqljsAdapter(exp: ExportData, bytes: Uint8Array): Promise<DataAdapter> {
  // The old sql.js math functions (floor/ceil …) as with sql.js 1.15: the histogram buckets of
  // the HTML export must stay as they are (the export check compares them with the server).
  const SQL = await initSqlJs({ wasmBinary: wasmBinary() as unknown as ArrayBuffer, useOldExtensionFunctions: true });
  const db: Database = new SQL.Database(bytes);
  upgradeLegacy(db);
  db.run(KEEP_WITHOUT_SOURCE);
  const cat = new Catalog(exp.descriptions);
  // Derived structures (schema ≥ 5, ADR 0013): counters, time fields, conversations, map.
  const schema = Number((db.exec("SELECT value FROM meta WHERE key = 'schema_version'")[0]?.values[0]?.[0] as string | undefined) ?? 0);
  cat.derived = schema >= 5;
  type Stat = { id: number; descriptionId: string; n: number; timed: number; errors: number; deleted: number | null; dup: number; dupDeleted: number };
  // `deleted` from schema 6; otherwise counted live (like `flown6-query/src/derived.rs`). Duplicates from schema 8.
  const stats: Stat[] = cat.derived
    ? (db.exec(`SELECT id, description_id, n, timed, errors, ${schema >= 6 ? "deleted" : "NULL"}, ${schema >= 8 ? "duplicates, duplicates_deleted" : "0, 0"} FROM description_stats ORDER BY id`)[0]?.values ?? []).map((r) => ({
        id: Number(r[0]),
        descriptionId: String(r[1]),
        n: Number(r[2]),
        timed: Number(r[3]),
        errors: Number(r[4]),
        deleted: r[5] === null ? null : Number(r[5]),
        dup: Number(r[6]),
        dupDeleted: Number(r[7])
      }))
    : [];
  if (schema >= 8) cat.dupDescs = new Set(stats.filter((s) => s.dup > 0).map((s) => s.descriptionId));
  cat.dupGroups = (db.exec("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'dup_groups'")[0]?.values.length ?? 0) > 0;
  // Full-text index with folding of German spellings (tokenizer `flown6_fold`, opt-in): read from
  // the schema only – sql.js does not know the tokenizer and never opens `artifacts_fts`.
  cat.ftsFold = String(db.exec("SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'artifacts_fts'")[0]?.values[0]?.[0] ?? "").includes("flown6_fold");
  const fields: EventField[] = cat.derived
    ? (db.exec("SELECT id, description_id, field, label, n FROM event_fields ORDER BY id")[0]?.values ?? []).map((r) => ({
        id: Number(r[0]),
        descriptionId: String(r[1]),
        field: String(r[2]),
        label: String(r[3]),
        n: Number(r[4])
      }))
    : [];
  const fieldName = new Map(fields.map((f) => [f.id, f.field]));
  const statsIn = (scope: string[] | null) => stats.filter((s) => !scope || scope.includes(s.descriptionId));

  // In-memory sidecar replacement, same tables as case.notes.db.
  db.run("ATTACH DATABASE ':memory:' AS notes");
  db.run(
    "CREATE TABLE notes.tags (id INTEGER PRIMARY KEY, name TEXT, color TEXT);" +
      "CREATE TABLE notes.tag_links (target TEXT, tag_id INTEGER, PRIMARY KEY (target, tag_id));" +
      // As in the sidecar: the targets of a tag in one index range (tag filters).
      "CREATE INDEX notes.tag_links_tag_target ON tag_links(tag_id, target);" +
      "CREATE TABLE notes.notes (id INTEGER PRIMARY KEY, target TEXT, text TEXT, author TEXT, created_at INTEGER, tag_id INTEGER);" +
      // Each row of a page counts its comments via `target`; without an index, one scan per row.
      "CREATE INDEX notes.notes_target ON notes(target);" +
      "CREATE TABLE notes.bookmarks (target TEXT PRIMARY KEY);" +
      "CREATE TABLE notes.lists (id INTEGER PRIMARY KEY, name TEXT, kind TEXT, policy TEXT, hits INTEGER, info TEXT);" +
      "CREATE TABLE notes.list_hits (list_id INTEGER, record_key TEXT, value TEXT, category TEXT, distance INTEGER);" +
      "CREATE INDEX notes.list_hits_key ON list_hits(record_key);" +
      "CREATE TABLE notes.list_file_hits (list_id INTEGER, sha256 TEXT, value TEXT, category TEXT, label TEXT, distance INTEGER);" +
      "CREATE INDEX notes.list_file_hits_sha ON list_file_hits(sha256);"
  );
  const n = exp.notes;
  if (n) {
    // Prepared statements: `db.run` with values recompiled the SQL for every row (noticeable
    // when opening the export with tens of thousands of tag assignments or list hits).
    const insert = (sql: string, rows: SqlValue[][]) => {
      if (!rows.length) return;
      const st = db.prepare(sql);
      try {
        for (const r of rows) st.run(r);
      } finally {
        st.free();
      }
    };
    insert("INSERT INTO notes.tags VALUES (?,?,?)", n.tags.map((t) => [t.id, t.name, t.color]));
    insert("INSERT OR IGNORE INTO notes.tag_links VALUES (?,?)", n.links.map((l) => [l.target, l.tagId]));
    insert("INSERT INTO notes.notes VALUES (?,?,?,?,?,?)", n.notes.map((x) => [x.id, x.target, x.text, x.author, x.createdAt, x.tagId ?? null]));
    if (n.packed) {
      const p = n.packed;
      insert("INSERT OR IGNORE INTO notes.tag_links VALUES (?,?)", p.linksByTag.flatMap(([tag, targets]) => targets.map((target) => [target, tag])));
      insert("INSERT INTO notes.notes VALUES (?,?,?,?,?,?)", p.notes.map(([id, target, text, author, at, tag]) => [id, target, p.texts[text] ?? "", author, at, tag]));
    }
    insert("INSERT OR IGNORE INTO notes.bookmarks VALUES (?)", n.bookmarks.map((b) => [b]));
    insert("INSERT INTO notes.lists VALUES (?,?,?,?,?,?)", (n.lists ?? []).map((l) => [l.id, l.name, l.kind, l.policy, l.hits, JSON.stringify(l)]));
    insert("INSERT INTO notes.list_hits VALUES (?,?,?,?,?)", (n.listHits ?? []) as SqlValue[][]);
    insert("INSERT INTO notes.list_file_hits VALUES (?,?,?,?,?,?)", (n.listFileHits ?? []) as SqlValue[][]);
  }

  let ftsReady = false;
  const ensureFts = (sql: string) => {
    if (ftsReady || !sql.includes("wb_fts")) return;
    if (cat.ftsFold) {
      // Like `flown6_fold`: every record in both forms (`exportForms`), searched by `ftsQuery`
      // with both forms of a word.
      db.create_function("wb_fold", (text: SqlValue, n: SqlValue) => (typeof text === "string" ? exportForms(text)[n === 1 ? 1 : 0] : text));
      db.run("CREATE VIRTUAL TABLE wb_fts USING fts4(data, folded, tokenize=unicode61 \"remove_diacritics=1\")");
      db.run("INSERT INTO wb_fts(docid, data, folded) SELECT id, wb_fold(data, 0), wb_fold(data, 1) FROM artifacts");
    } else {
      db.run("CREATE VIRTUAL TABLE wb_fts USING fts4(data, tokenize=unicode61 \"remove_diacritics=1\")");
      db.run("INSERT INTO wb_fts(docid, data) SELECT id, data FROM artifacts");
    }
    ftsReady = true;
  };

  const all = (sql: string, values: Bind[] = []): SqlValue[][] => {
    ensureFts(sql);
    const st = db.prepare(sql);
    try {
      st.bind(values as SqlValue[]);
      const out: SqlValue[][] = [];
      while (st.step()) out.push(st.get());
      return out;
    } finally {
      st.free();
    }
  };
  const one = (sql: string, values: Bind[] = []) => all(sql, values)[0] ?? [];
  const count = (sql: string, values: Bind[] = []) => Number(one(sql, values)[0] ?? 0);

  // Hits of a record (like `record_hits_json`).
  const recordHits = (key: string): ListHit[] =>
    key
      ? all(
          "SELECT lh.list_id, l.name, l.kind, l.policy, lh.value, lh.category, " +
            "(SELECT max(f.label) FROM notes.list_file_hits f WHERE f.list_id = lh.list_id AND f.value = lh.value), lh.distance " +
            "FROM notes.list_hits lh JOIN notes.lists l ON l.id = lh.list_id WHERE lh.record_key = ? ORDER BY l.policy, l.name, lh.value LIMIT 200",
          [key]
        ).map((r) => ({
          listId: Number(r[0]),
          name: String(r[1]),
          kind: String(r[2]) as ListHit["kind"],
          policy: String(r[3]) as ListHit["policy"],
          value: String(r[4]),
          category: r[5] === null ? null : String(r[5]),
          label: r[6] === null ? null : String(r[6]),
          distance: num(r[7])
        }))
      : [];
  // Hits of lists with effect "Highlight" per description (like `add_alert_counts`).
  /** Counts of the subcategories of "Media" and "Documents"; like `kind_counts` in api.rs. */
  const kindCounts = (w: Sql): { kinds: Record<string, number>; groups: Record<string, number> } => {
    const rows = w.clauses.length
      ? all(`SELECT ${KIND_EXPR}, count(DISTINCT a.id) FROM ${fromFor(sqlOf(w))} JOIN artifact_media kam ON kam.artifact_id = a.id JOIN media km ON km.sha256 = kam.media_sha256 WHERE ${sqlOf(w)} GROUP BY 1 ORDER BY 1`, w.values)
      : all(`SELECT ${KIND_EXPR}, count(DISTINCT kam.artifact_id) FROM artifact_media kam JOIN media km ON km.sha256 = kam.media_sha256 GROUP BY 1 ORDER BY 1`);
    const kinds: Record<string, number> = {};
    for (const r of rows) kinds[String(r[0])] = Number(r[1]);
    const under = (list: string) => {
      const k = kindClause(list, cat);
      if (!k) return 0;
      const clauses = [...w.clauses, k[0]].join(" AND ");
      return count(`SELECT count(*) FROM ${fromFor(clauses)} WHERE ${clauses}`, [...w.values, ...k[1]]);
    };
    for (const k of ["media-other", "documents-other"]) {
      const n = under(k);
      if (n > 0) kinds[k] = n;
      else delete kinds[k];
    }
    const sorted: Record<string, number> = {};
    for (const k of Object.keys(kinds).sort()) sorted[k] = kinds[k];
    return { kinds: sorted, groups: { media: under(MEDIA_KINDS.join(",")), documents: under(`${DOCUMENT_KINDS.join(",")},notes`) } };
  };
  const addAlerts = <T extends { descriptionId: string; alerts?: number }>(w: Sql, items: T[]): T[] => {
    if (!count("SELECT EXISTS (SELECT 1 FROM notes.lists WHERE policy = 'alert' AND hits > 0)")) return items;
    const counts = new Map(
      all(
        `SELECT a.description_id, count(*) FROM ${fromFor(sqlOf(w))} WHERE ${sqlOf(w)} AND a.record_key IN ` +
          "(SELECT lh.record_key FROM notes.list_hits lh JOIN notes.lists ll ON ll.id = lh.list_id WHERE ll.policy = 'alert') GROUP BY 1",
        w.values
      ).map((r) => [String(r[0]), Number(r[1])])
    );
    for (const it of items) {
      const c = counts.get(it.descriptionId);
      if (c) it.alerts = c;
    }
    return items;
  };

  // File system view without image: paths from `source_files` (like `load_index`/`list_json` in files.rs).
  type CaseFile = { sha256: string; md5: string; records: number; media: string | null; mime: string | null; hasThumb: boolean };
  type FileRow = { path: string; size: number; mtime: number | null; ctime: number | null; atime: number | null; btime: number | null; localTimes?: string[] };
  // Versions (ADR 0064): one stack per original path, the displayed version first.
  type Stack = { orig: string; members: FileRow[]; kind: VersionState; differs: number };
  let filesIdx: { rows: FileRow[]; byPath: Map<string, CaseFile>; stacks: Stack[]; ids: Map<string, number> } | null = null;
  const fileIndex = () => {
    if (filesIdx) return filesIdx;
    const records = new Map(all("SELECT source_file_id, count(*) FROM artifacts GROUP BY 1").map((r) => [Number(r[0]), Number(r[1])]));
    const media = new Map(all("SELECT source_file_id, sha256, mime, thumb IS NOT NULL FROM media WHERE source_file_id IS NOT NULL AND offset IS NULL").map((r) => [Number(r[0]), [String(r[1]), r[2] === null ? null : String(r[2]), Number(r[3]) === 1] as const]));
    const rows: FileRow[] = [];
    const byPath = new Map<string, CaseFile>();
    const ids = new Map<string, number>();
    for (const r of all("SELECT id, path, size, sha256, md5, mtime, ctime, atime, btime, local_times FROM source_files ORDER BY path")) {
      const id = Number(r[0]);
      const path = String(r[1]);
      const m = media.get(id);
      ids.set(path, id);
      // Name only (like `content_unknown` in files.rs): no hash, also in case files that stored that of zero bytes.
      const unknown = contentUnknown(path, Math.max(0, Number(r[2])));
      byPath.set(path, { sha256: unknown ? "" : String(r[3]), md5: unknown ? "" : String(r[4]), records: records.get(id) ?? 0, media: unknown ? null : (m?.[0] ?? null), mime: m?.[1] ?? null, hasThumb: unknown ? false : (m?.[2] ?? false) });
      // Local times without zone (ADR 0088; column added in memory for older files, then NULL).
      const local = r[9] ? String(r[9]).split(",").filter(Boolean) : [];
      rows.push({ path, size: Math.max(0, Number(r[2])), mtime: num(r[5]), ctime: num(r[6]), atime: num(r[7]), btime: num(r[8]), ...(local.length ? { localTimes: local } : {}) });
    }
    const keyed = rows.map((r) => {
      const o = origin(r.path, r.size);
      // Older case files: a further deleted file with the same path carries a discriminator in
      // its name (`twice.txt.81`); it stacks at the true path if that exists in the same state.
      const legacy = o.kind !== "current" && o.kind !== "carved" ? legacyDupOrigin(r.path, (p) => ids.has(p)) : null;
      return { r, o: legacy ? { ...o, orig: legacy } : o };
    });
    keyed.sort((a, b) => {
      if (a.o.orig !== b.o.orig) return a.o.orig < b.o.orig ? -1 : 1;
      const [x1, y1] = versionOrder(a.o.kind, a.o.snapshot);
      const [x2, y2] = versionOrder(b.o.kind, b.o.snapshot);
      return x1 - x2 || y1 - y2 || (a.r.path < b.r.path ? -1 : a.r.path > b.r.path ? 1 : 0);
    });
    const stacks: Stack[] = [];
    for (const k of keyed) {
      const last = stacks[stacks.length - 1];
      if (last && last.orig === k.o.orig) last.members.push(k.r);
      else stacks.push({ orig: k.o.orig, members: [k.r], kind: k.o.kind, differs: 0 });
    }
    const key = (r: FileRow) => ({ size: r.size, mtime: r.mtime, hash: byPath.get(r.path)?.sha256 || null });
    for (const st of stacks) {
      if (st.kind !== "current") continue;
      const cur = key(st.members[0]);
      st.differs = st.members.slice(1).filter((m) => compareVersion(origin(m.path, m.size).kind, key(m), cur) === "differs").length;
    }
    filesIdx = { rows, byPath, stacks, ids };
    return filesIdx;
  };
  // Folder filter (ADR 0069): source files of the stacks in or below the folders (all versions).
  const inFolder = (orig: string, dir: string, recursive: boolean) => {
    const rest = dir ? (orig.startsWith(`${dir}/`) ? orig.slice(dir.length + 1) : null) : orig;
    return rest !== null && (recursive || !rest.includes("/"));
  };
  cat.folderFiles = (dirs, recursive) => {
    const idx = fileIndex();
    const out: number[] = [];
    for (const st of idx.stacks)
      if (dirs.some((d) => inFolder(st.orig, d, recursive)))
        for (const m of st.members) {
          const id = idx.ids.get(m.path);
          if (id !== undefined) out.push(id);
        }
    return out.sort((a, b) => a - b);
  };
  // Matching records per subfolder of `parent` (like `folders::counts`).
  const folderCounts = (rawParent: string, q: Query) => {
    const parent = rawParent.replace(/^\/+|\/+$/g, "");
    const idx = fileIndex();
    if (parent && !idx.stacks.some((st) => st.orig.startsWith(`${parent}/`))) throw new Error("folder not found");
    const listing = filesListing(parent);
    const child = new Map<number, number>();
    const here = new Set<number>();
    const prefix = parent ? parent.length + 1 : 0;
    const names = listing.dirs.map((d) => d.name);
    for (const st of idx.stacks) {
      if (parent && !st.orig.startsWith(`${parent}/`)) continue;
      const rest = st.orig.slice(prefix);
      const slash = rest.indexOf("/");
      for (const m of st.members) {
        const id = idx.ids.get(m.path);
        if (id === undefined) continue;
        if (slash < 0) here.add(id);
        else child.set(id, names.indexOf(rest.slice(0, slash)));
      }
    }
    const p = toParams(q);
    for (const k of ["parent", "folders", "foldersMode", "foldersRecursive"]) delete p[k];
    if (parent) p.folders = JSON.stringify([parent]);
    const w = artifactWhere(p, cat, ALL);
    const n = names.map(() => 0);
    let inParent = 0;
    for (const r of all(`SELECT a.source_file_id FROM ${FROM} WHERE ${sqlOf(w)}`, w.values)) {
      const id = Number(r[0]);
      const i = child.get(id);
      if (i !== undefined && i >= 0) n[i] += 1;
      else if (here.has(id)) inParent += 1;
    }
    return {
      parent,
      complete: true,
      folders: listing.dirs.map((d, i) => ({ name: d.name, path: d.path, files: d.files ?? 0, n: n[i] })),
      here: inParent
    };
  };
  const fileVersions = (rawPath: string) => {
    const idx = fileIndex();
    const path = rawPath.replace(/^\/+|\/+$/g, "");
    const st = idx.stacks.find((x) => x.orig === path);
    if (!st) return { path, versions: [] as FileVersionRow[] };
    const key = (r: FileRow) => ({ size: r.size, mtime: r.mtime, hash: idx.byPath.get(r.path)?.sha256 || null });
    const curRow = st.members.find((m) => origin(m.path, m.size).kind === "current");
    const cur = curRow ? key(curRow) : null;
    return {
      path,
      versions: st.members.map((m) => {
        const o = origin(m.path, m.size);
        const c = idx.byPath.get(m.path);
        return {
          name: m.path.split("/").pop() ?? m.path,
          path: m.path,
          kind: "file",
          size: m.size,
          mtime: m.mtime,
          ctime: m.ctime,
          atime: m.atime,
          btime: m.btime,
          ...(m.localTimes ? { localTimes: m.localTimes } : {}),
          inCase: !!c,
          sha256: c?.sha256 || null,
          md5: c?.md5 ? c.md5 : null,
          ...(contentUnknown(m.path, m.size) ? { contentUnknown: true } : {}),
          records: c?.records ?? 0,
          media: c?.media ?? null,
          mime: c?.mime ?? null,
          hasThumb: c?.hasThumb ?? false,
          state: o.kind,
          source: o.state ?? undefined,
          snapshot: o.snapshot,
          compare: o.kind === "current" ? "same" : compareVersion(o.kind, key(m), cur)
        } as FileVersionRow;
      })
    };
  };
  const filesListing = (rawDir: string, q?: string, page?: FilesPage) => {
    const MAX_FILES = 5000;
    const idx = fileIndex();
    const dir = rawDir.replace(/^\/+|\/+$/g, "");
    // By original path, versions stacked (like `stacked_part` in files.rs).
    const rows = dir ? idx.stacks.filter((f) => f.orig.startsWith(`${dir}/`)) : idx.stacks;
    const prefix = dir ? dir.length + 1 : 0;
    const dirs = new Map<string, [number, number, number, boolean]>();
    const files: FileEntry[] = [];
    let totalFiles = 0;
    const needle = q?.toLowerCase() || null;
    const fileJson = (st: Stack, name: string): FileEntry => {
      const f = st.members[0];
      const c = idx.byPath.get(f.path);
      return {
        name,
        path: f.path,
        kind: "file",
        size: f.size,
        mtime: f.mtime,
        ctime: f.ctime,
        atime: f.atime,
        btime: f.btime,
        ...(f.localTimes ? { localTimes: f.localTimes } : {}),
        inCase: !!c,
        sha256: c?.sha256 || null,
        md5: c?.md5 ? c.md5 : null,
        ...(contentUnknown(f.path, f.size) ? { contentUnknown: true } : {}),
        records: c?.records ?? 0,
        media: c?.media ?? null,
        mime: c?.mime ?? null,
        hasThumb: c?.hasThumb ?? false,
        ...(st.orig !== f.path ? { orig: st.orig } : {}),
        ...(st.kind !== "current" ? { state: st.kind } : {}),
        ...(st.members.length > 1 ? { versions: st.members.length - 1 } : {}),
        ...(st.differs ? { differs: st.differs } : {})
      };
    };
    // `pending` like the server: the export has no image whose file list is still being read.
    const base = { source: "case" as const, dir, pending: false, imageFiles: null, caseFiles: idx.rows.length };
    // Flat list (recursive or search), paged like `list_part` in files.rs.
    if (needle || page?.recursive) {
      const offset = Math.max(0, page?.offset ?? 0);
      const limit = Math.min(MAX_FILES, Math.max(1, page?.limit ?? MAX_FILES));
      const hits = needle ? rows.filter((f) => f.orig.toLowerCase().includes(needle)) : rows;
      for (const f of hits.slice(offset, offset + limit)) files.push(fileJson(f, f.orig.slice(Math.min(prefix, f.orig.length))));
      return { ...base, dirs: [] as FileEntry[], files, totalFiles: hits.length, truncated: offset + files.length < hits.length, flat: true, offset };
    }
    const dirOffset = Math.max(0, page?.offset ?? 0);
    const dirLimit = Math.min(MAX_FILES, Math.max(1, page?.limit ?? MAX_FILES));
    const sortBy = page?.sort && /^(name|size|mtime|btime)\.(asc|desc)$/.test(page.sort) ? page.sort : null;
    const direct: Array<{ f: Stack; rest: string }> = [];
    for (const f of rows) {
      const rest = f.orig.slice(Math.min(prefix, f.orig.length));
      const slash = rest.indexOf("/");
      if (slash >= 0) {
        const head = rest.slice(0, slash);
        const d = dirs.get(head) ?? [0, 0, 0, false];
        d[0] += 1;
        d[1] += f.members[0].size;
        if (idx.byPath.has(f.members[0].path)) d[2] += 1;
        if (f.kind === "current") d[3] = true;
        dirs.set(head, d);
      } else if (sortBy) {
        direct.push({ f, rest });
        totalFiles += 1;
      } else {
        if (totalFiles >= dirOffset && files.length < dirLimit) files.push(fileJson(f, rest));
        totalFiles += 1;
      }
    }
    // Files of a folder in the order asked for (files-04), like `sorted_direct` in files.rs.
    if (sortBy) {
      const [key, dirWord] = sortBy.split(".");
      const desc = dirWord === "desc";
      const val = (x: { f: Stack }): number | null => {
        const m = x.f.members[0];
        return key === "size" ? m.size : key === "mtime" ? (m.mtime ?? null) : key === "btime" ? (m.btime ?? null) : null;
      };
      const byName = (a: { rest: string }, b: { rest: string }) => cmp(a.rest.toLowerCase(), b.rest.toLowerCase()) || cmp(a.rest, b.rest);
      direct.sort((a, b) => {
        if (key === "name") return desc ? byName(b, a) : byName(a, b);
        const [x, y] = [val(a), val(b)];
        // Empty times last in both directions.
        if (x === null || y === null) return x === y ? byName(a, b) : x === null ? 1 : -1;
        return (desc ? y - x : x - y) || byName(a, b);
      });
      for (const x of direct.slice(dirOffset, dirOffset + dirLimit)) files.push(fileJson(x.f, x.rest));
    }
    const dirList = [...dirs.keys()].sort(cmp).map((name) => {
      const [n, size, inCase, current] = dirs.get(name)!;
      return { name, path: dir ? `${dir}/${name}` : name, kind: "dir", files: n, size, inCase, ...(current ? {} : { deleted: true }) } as FileEntry;
    });
    return { ...base, dirs: dirList, files, totalFiles, filesBelow: rows.length, truncated: dirOffset + files.length < totalFiles, flat: false, offset: dirOffset };
  };

  const mergedPrefixes = (): string[] => {
    try {
      const v = one("SELECT value FROM meta WHERE key = 'sources'")[0];
      return v ? (JSON.parse(String(v)) as Array<{ prefix?: string }>).map((s) => s.prefix).filter((p): p is string => typeof p === "string") : [];
    } catch {
      return [];
    }
  };
  // Relations (ADR 0030) like `relations::base_for`/`graph_for`: facts per selection, graph per level
  // and time range; both stay in memory (the export does not change).
  const relBases = new Map<string, Base>();
  const relGraphs = new Map<string, Graph>();
  const relGraph = (q: Query, r: RelRequest): { base: Base; graph: Graph } => {
    const p = toParams(q);
    const defs = new Map<string, Def>();
    for (const d of cat.descs) {
      const def = defOf(d.views?.chat, d.app?.package ?? "", d.category);
      if (def) defs.set(d.id, def);
    }
    const scope = scopeIds(p, cat);
    const ids = [...defs].filter(([id, d]) => d.category !== "contacts" && (!scope || scope.includes(id))).map(([id]) => id);
    const contacts = [...defs].filter(([, d]) => d.category === "contacts").map(([id]) => id);
    const rest = { ...p };
    for (const k of ["description", "descriptions", "category", "group"]) delete rest[k];
    const w = artifactWhere(rest, cat, ALL);
    const pc: Params = {};
    for (const k of ["sources", "deleted", "dedupe"]) if (k in p) pc[k] = p[k]!;
    const wc = artifactWhere(pc, cat, ALL);
    const wl = artifactWhere(p, cat, ALL);
    const baseKey = JSON.stringify([ids, sqlOf(w), w.values, sqlOf(wc), wc.values, sqlOf(wl), wl.values]);
    let base = relBases.get(baseKey);
    if (!base) {
      const b = new Builder(defs, mergedPrefixes());
      for (const [where, list] of [
        [w, ids],
        [wc, contacts]
      ] as Array<[Sql, string[]]>) {
        if (!list.length) continue;
        for (const row of all(`SELECT a.id, a.description_id, a.data, a.ts / 1000000, s.path, a.record_key FROM ${FROM} WHERE ${sqlOf(where)} AND a.description_id IN (${placeholders(list.length)})`, [...where.values, ...list]))
          b.addRow(Number(row[0]), String(row[1]), String(row[2]), num(row[3]), String(row[4]), String(row[5] ?? ""));
      }
      // Only positions of the device link it to places (`views.map.subject: device`, G2), like the server.
      const deviceMaps = cat.descs.filter((d) => d.views?.map?.subject === "device").map((d) => d.id);
      if (deviceMaps.length && count("SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'locations')")) {
        for (const row of all(
          `SELECT g.artifact_id, g.lat, g.lon, g.t, s.path FROM locations g JOIN artifacts a ON a.id = g.artifact_id JOIN source_files s ON s.id = a.source_file_id WHERE g.description_id IN (${placeholders(deviceMaps.length)}) AND ${sqlOf(wl)}`,
          [...deviceMaps, ...wl.values]
        ))
          b.addLocation(Number(row[0]), Number(row[1]), Number(row[2]), num(row[3]), String(row[4]));
      }
      base = b.finish();
      if (relBases.size >= 3) relBases.delete(relBases.keys().next().value as string);
      relBases.set(baseKey, base);
    }
    const from = typeof r.from === "number" ? Math.floor(r.from) : null;
    const to = typeof r.to === "number" ? Math.floor(r.to) : null;
    // "kennung": identifier level as spelled before 2026-11 (German API values), still accepted.
    const personLevel = r.level !== "identifier" && (r.level as string) !== "kennung";
    const key = JSON.stringify([baseKey, personLevel, from, to]);
    let graph = relGraphs.get(key);
    if (!graph) {
      const annotated = new Set(
        all(
          "SELECT a.id FROM artifacts a WHERE a.record_key IN (SELECT substr(target, 3) FROM notes.tag_links WHERE substr(target, 1, 2) = 'r:' " +
            "UNION SELECT substr(target, 3) FROM notes.notes WHERE substr(target, 1, 2) = 'r:')"
        ).map((x) => Number(x[0]))
      );
      graph = buildGraph(base, n?.relations ?? null, personLevel, from, to, annotated);
      if (relGraphs.size >= 8) relGraphs.delete(relGraphs.keys().next().value as string);
      relGraphs.set(key, graph);
    }
    return { base, graph };
  };
  const mediaState = (sha: string) => exp.media[sha] ?? "missing";
  // The copy a record's `media_ref` value points to (like `own_media_path` in the server).
  const ownMediaPath = (sha: string, value: unknown, recordPath: string, stored: string | null): string | null => {
    const refs = (Array.isArray(value) ? value : [value]).filter((v): v is string => typeof v === "string" && v.length <= 4096);
    const perRef = refs.map((v) => mediaRefPaths(recordPath, v));
    if (stored !== null && perRef.some((c) => c.includes(stored))) return stored;
    // Exact paths of all references first, then relative to ancestors; at most 64 lookups.
    const depth = Math.max(0, ...perRef.map((c) => c.length));
    const candidates: string[] = [];
    for (let i = 0; i < depth && candidates.length < 64; i++) for (const c of perRef) if (i < c.length && candidates.length < 64) candidates.push(c[i]!);
    for (const c of candidates) {
      const hit = one("SELECT path FROM source_files WHERE path = ? AND sha256 = ?", [c, sha]);
      if (hit.length) return String(hit[0]);
    }
    return null;
  };
  const fillMedia = (rows: ArtifactRow[]) => {
    const ids = rows.map((r) => r.id);
    const rowById = new Map(rows.map((r) => [r.id, r] as const));
    const byId = new Map<number, MediaRef[]>();
    for (let i = 0; i < ids.length; i += 400) {
      const chunk = ids.slice(i, i + 400);
      const res = all(
        "SELECT am.artifact_id, am.media_sha256, am.field, NULLIF(m.md5, ''), m.mime, m.size, m.thumb IS NOT NULL, sm.path, am.match_method, am.match_candidates, " +
          "(SELECT group_concat(DISTINCT lf.list_id) FROM notes.list_file_hits lf WHERE lf.sha256 = am.media_sha256), " +
          (schema >= 9 ? "(SELECT group_concat(vf.t_ms) FROM (SELECT t_ms FROM video_frames WHERE sha256 = am.media_sha256 ORDER BY idx) vf) " : "NULL ") +
          ", m.offset IS NOT NULL " +
          "FROM artifact_media am LEFT JOIN media m ON m.sha256 = am.media_sha256 LEFT JOIN source_files sm ON sm.id = m.source_file_id " +
          `WHERE am.artifact_id IN (${placeholders(chunk.length)}) ORDER BY am.artifact_id, am.rowid`,
        chunk
      );
      for (const r of res) {
        const sha = String(r[1]);
        const st = mediaState(sha);
        const row = rowById.get(Number(r[0]));
        const stored = r[7] === null ? null : String(r[7]);
        const path = Number(r[12]) === 1 || !row ? stored : (ownMediaPath(sha, row.data[String(r[2])], row.path, stored) ?? stored);
        const m: MediaRef = {
          sha256: sha,
          field: String(r[2]),
          md5: r[3] === null ? null : String(r[3]),
          mime: r[4] === null ? null : String(r[4]),
          size: num(r[5]),
          hasThumb: Number(r[6]) === 1,
          path,
          blocked: st === "blocked",
          available: st === "file" ? "file" : null,
          match: r[8] === null ? null : (String(r[8]) as MediaRef["match"]),
          candidates: num(r[9]),
          lists: intList(r[10]),
          stack: null,
          // Filmstrip (schema 9), in frame order; like `ms_list` in the server.
          frames: st === "blocked" || r[11] === null ? [] : String(r[11]).split(",").map(Number).filter(Number.isFinite)
        };
        const list = byId.get(Number(r[0])) ?? [];
        list.push(m);
        byId.set(Number(r[0]), list);
      }
    }
    for (const r of rows) r.media = byId.get(r.id) ?? [];
    // Size of the duplicate group (ADR 0072); like `fill_duplicates` in the server.
    if (cat.dupGroups)
      for (let i = 0; i < ids.length; i += 400) {
        const chunk = ids.slice(i, i + 400);
        const n = new Map(all(`SELECT artifact_id, n FROM dup_groups WHERE artifact_id IN (${placeholders(chunk.length)})`, chunk).map((r) => [Number(r[0]), Number(r[1])]));
        for (const r of rows) {
          const k = n.get(r.id);
          if (k !== undefined) r.duplicateCount = k - 1;
        }
      }
    // Local field times and the fallback time field (schema 12); like `fill_local_times` in the server.
    for (let i = 0; i < ids.length; i += 400) {
      const chunk = ids.slice(i, i + 400);
      const found = new Map(
        all(`SELECT id, local_times, ts_field FROM artifacts WHERE id IN (${placeholders(chunk.length)}) AND (local_times IS NOT NULL OR ts_field IS NOT NULL)`, chunk).map((r) => [Number(r[0]), r] as const)
      );
      for (const r of rows) {
        const f = found.get(r.id);
        if (!f) continue;
        const l = f[1] === null || f[1] === undefined ? [] : String(f[1]).split(",").filter(Boolean);
        if (l.length) r.localTimes = l;
        if (f[2] !== null && f[2] !== undefined && f[2] !== "") r.tsField = String(f[2]);
      }
    }
    // Local times without zone of records that are a file itself (ADR 0088); like `fill_local_times` in the server.
    const fileRows = rows.filter((r) => cat.get(r.descriptionId)?.sourceKind === "file");
    const sfIds = [...new Set(fileRows.map((r) => r.sourceFileId))];
    for (let i = 0; i < sfIds.length; i += 400) {
      const chunk = sfIds.slice(i, i + 400);
      const local = new Map(all(`SELECT id, local_times FROM source_files WHERE id IN (${placeholders(chunk.length)}) AND local_times IS NOT NULL AND local_times <> ''`, chunk).map((r) => [Number(r[0]), String(r[1]).split(",").filter(Boolean)]));
      for (const r of fileRows) {
        const l = local.get(r.sourceFileId);
        if (l?.length) r.localTimes = [...new Set([...(r.localTimes ?? []), ...l])].sort();
      }
    }
    return rows;
  };

  // One pass like `histogram` in the server: span and buckets in memory.
  const histogram = (fromSql: string, timeExpr: string, w: Sql, buckets: number): Histogram => {
    const ts = all(`SELECT ${timeExpr} FROM ${fromSql} WHERE ${sqlOf(w)} AND ${timeExpr} IS NOT NULL`, w.values).map((r) => Number(r[0]));
    if (!ts.length) return { min: null, max: null, counts: [] };
    let lo = ts[0];
    let hi = ts[0];
    for (const t of ts) {
      if (t < lo) lo = t;
      if (t > hi) hi = t;
    }
    const span = Math.max(hi - lo, 1) + 1;
    const counts = new Array(buckets).fill(0) as number[];
    for (const t of ts) {
      const i = Math.floor(((t - lo) * buckets) / span);
      if (i >= 0 && i < buckets) counts[i] += 1;
    }
    return { min: lo, max: hi, counts };
  };

  /** FROM for artifacts: `source_files` only if a clause needs it (like `from_for`). */
  const fromFor = (...parts: string[]) => (parts.some((x) => refs(x, "s")) ? FROM : "artifacts a");
  const includeTotal = (p: Params) => !["false", "0"].includes(p.includeTotal ?? "");

  /** Artifacts for IDs in the order of the IDs (duplicates loaded once). */
  const rowsByIds = (ids: number[]) => {
    const uniq = [...new Set(ids)].sort((x, y) => x - y);
    const byId = new Map<number, ArtifactRow>();
    for (let i = 0; i < uniq.length; i += 500) {
      const chunk = uniq.slice(i, i + 500);
      for (const r of all(`SELECT ${ARTIFACT_COLS} FROM ${FROM} WHERE a.id IN (${placeholders(chunk.length)})`, chunk)) {
        const row = artifactRow(r, 0);
        byId.set(row.id, row);
      }
    }
    fillMedia([...byId.values()]);
    return byId;
  };

  /** Count for the filter; without filter (scope only) from the counters, like `artifact_count`. */
  const artifactCount = (p: Params, w: Sql) => {
    // "Each file once": the counters do not know it (like `artifact_count`), so count exactly.
    if (cat.derived && !hasRange(p) && !w.clauses.some(isFileOnce)) {
      const rest = artifactWhere(p, cat, { scope: false, range: false, columns: true, events: false });
      const st = statsIn(scopeIds(p, cat));
      if (!rest.clauses.length) return st.reduce((a, s) => a + s.n, 0);
      // Merge duplicates alone (schema 8): counter minus duplicates; like `artifact_count`.
      if (hasDedupe(rest) && !withoutDedupe(rest).clauses.length) return st.reduce((a, s) => a + s.n - s.dup, 0);
      if (rest.clauses.length === 1 && rest.clauses[0] === "a.ts IS NOT NULL") return st.reduce((a, s) => a + s.timed, 0);
    }
    return count(`SELECT count(*) FROM ${fromFor(sqlOf(w))} WHERE ${sqlOf(w)}`, w.values);
  };

  const artifactsPage = (p: Params, defaultLimit: number) => {
    const w = artifactWhere(p, cat, ALL);
    const [order, ov] = orderBy(p, false, cat);
    const [offset, limit] = paging(p, defaultLimit);
    const withTotal = includeTotal(p);
    const take = withTotal ? limit : limit + 1;
    // First the IDs (via indexes, without `data`), then the rows.
    const ids = all(`SELECT a.id FROM ${fromFor(sqlOf(w), order)} WHERE ${sqlOf(w)} ORDER BY ${order} LIMIT ${take} OFFSET ${offset}`, [...w.values, ...ov]).map((r) => Number(r[0]));
    const total = withTotal ? artifactCount(p, w) : -1;
    const hasMore = withTotal ? offset + ids.length < total : ids.length > limit;
    const byId = rowsByIds(ids.slice(0, limit));
    const rows = ids.slice(0, limit).flatMap((id) => byId.get(id) ?? []);
    return { total, offset, limit, hasMore, rows };
  };

  const threadCols =
    "t.d, t.thread, t.last_ts / 1000000, t.n, t.att, t.first_id, " +
    `(SELECT group_concat(tl.tag_id) FROM notes.tag_links tl WHERE tl.target = ${THREAD_TARGET}), ` +
    `(SELECT count(*) FROM notes.notes nt WHERE nt.target = ${THREAD_TARGET}), ` +
    (cat.derived
      ? "t.path, t.sha256, t.participants, (SELECT count(*) FROM thread_participants tp WHERE tp.thread_id = t.id)"
      : "(SELECT s.path FROM artifacts x JOIN source_files s ON s.id = x.source_file_id WHERE x.id = t.first_id), " +
        "(SELECT s.sha256 FROM artifacts x JOIN source_files s ON s.id = x.source_file_id WHERE x.id = t.first_id), NULL, NULL");

  /** Distinct senders and recipients of a conversation (live, like `fill_participants` in the server). */
  const participantCount = (d: string, thread: string) => {
    const chat = cat.get(d)?.views?.chat;
    if (!chat) return 0;
    const names = new Set<string>();
    for (const f of [chat.sender, chat.recipient].filter((x): x is string => !!x)) {
      for (const [v] of all(
        "SELECT DISTINCT CAST(json_extract(data, ?1) AS TEXT) FROM artifacts WHERE description_id = ?2 AND coalesce(CAST(json_extract(data, ?3) AS TEXT), '') = ?4 AND json_extract(data, ?1) IS NOT NULL",
        [jpath(f), d, jpath(chat.thread), thread]
      ))
        names.add(String(v));
    }
    return names.size;
  };

  const participants = (d: string, thread: string) => {
    const chat = cat.get(d)?.views?.chat;
    if (!chat) return "";
    const names: string[] = [];
    for (const f of [chat.sender, chat.recipient].filter((x): x is string => !!x)) {
      for (const [v] of all(
        "SELECT DISTINCT CAST(json_extract(data, ?1) AS TEXT) FROM artifacts WHERE description_id = ?2 AND coalesce(CAST(json_extract(data, ?3) AS TEXT), '') = ?4 AND json_extract(data, ?1) IS NOT NULL ORDER BY 1 LIMIT 50",
        [jpath(f), d, jpath(chat.thread), thread]
      )) {
        if (!names.includes(String(v))) names.push(String(v));
      }
    }
    // Byte order like `list.sort()` in Rust, not UTF-16.
    return names.sort(cmp).join(", ");
  };

  const threadRow = (r: SqlValue[]): ThreadRow => ({
    key: `${r[0]}|${r[1]}`,
    descriptionId: String(r[0]),
    thread: String(r[1]),
    lastActivity: num(r[2]),
    messageCount: Number(r[3]),
    attachmentCount: Number(r[4]),
    tags: intList(r[6]),
    comments: Number(r[7]),
    path: r[8] === null ? null : String(r[8]),
    sourceSha256: r[9] === null ? null : String(r[9]),
    participants: cat.derived ? String(r[10]) : participants(String(r[0]), String(r[1])),
    participantCount: cat.derived ? num(r[11]) : participantCount(String(r[0]), String(r[1]))
  });

  // Like `split_key` in the server: without `|` the key is invalid (400 there).
  const splitKey = (key: string): [string, string] => {
    const i = key.indexOf("|");
    if (i < 0) throw new Error("key: <beschreibung>|<thread>");
    return [key.slice(0, i), key.slice(i + 1)];
  };
  /** `from`/`to` of the lanes like `lanes_params`: floating point, truncated toward zero. */
  const lanesBound = (p: Params, k: string) => {
    const v = parseFloat64(p[k]);
    return v === null ? null : Math.trunc(v);
  };
  /** Integer parameter like `p.get(k).and_then(|v| v.parse().ok()).unwrap_or(def).clamp(lo, hi)`. */
  const intParam = (p: Params, k: string, def: number, lo: number, hi: number) => Math.min(hi, Math.max(lo, parseInt64(p[k]) ?? def));
  // Merged case: the source (first path component) per map point, like `add_point_sources`.
  const addPointSources = <T extends { id: number; source?: string }>(points: T[]): T[] => {
    const v = one("SELECT value FROM meta WHERE key = 'sources'")[0];
    if (v === null || v === undefined || v === "[]") return points;
    const byId = new Map<number, string>();
    const ids = points.map((x) => x.id);
    for (let i = 0; i < ids.length; i += 500) {
      const chunk = ids.slice(i, i + 500);
      for (const r of all(`SELECT a.id, s.path FROM ${FROM} WHERE a.id IN (${placeholders(chunk.length)})`, chunk)) byId.set(Number(r[0]), String(r[1]).split("/")[0] ?? "");
    }
    for (const x of points) {
      const src = byId.get(x.id);
      if (src !== undefined) x.source = src;
    }
    return points;
  };

  const threadOne = (d: string, thread: string) => {
    const tq = threadQuery({ description: d }, cat, false);
    const r = one(`SELECT ${threadCols} FROM ${tq.from} WHERE t.thread = ?`, [...tq.fromValues, thread]);
    if (!r.length) throw new Error(t("Not found"));
    return threadRow(r);
  };

  const without = (p: Params, keys: string[]) => {
    const q = { ...p };
    for (const k of keys) delete q[k];
    return q;
  };

  let unblur: Unblur = { all: true, images: [] };
  // Thumbnails as blob: URLs. A URL stays valid while a component holds it (`held`,
  // counted per `thumbUrl`/`frameUrl`, returned with `releaseThumb`); afterwards it sits in `idle`
  // (oldest first) and is only revoked once more than THUMBS_IDLE_MAX are there. Without this
  // limit, memory would grow without bound while paging through a gallery. A revoked URL
  // is recreated on the next request; a displayed one is never revoked.
  const THUMBS_IDLE_MAX = 2000;
  const held = new Map<string, { url: string | null; refs: number }>();
  const idle = new Map<string, string | null>();
  const acquireThumb = (key: string, load: () => unknown): string | null => {
    const h = held.get(key);
    if (h) {
      h.refs += 1;
      return h.url;
    }
    let url: string | null;
    if (idle.has(key)) {
      url = idle.get(key) ?? null;
      idle.delete(key);
    } else {
      const blob = load();
      url = blob instanceof Uint8Array ? URL.createObjectURL(new Blob([blob as BlobPart], { type: "image/jpeg" })) : null;
    }
    held.set(key, { url, refs: 1 });
    return url;
  };
  const releaseThumbKey = (key: string) => {
    const h = held.get(key);
    if (!h) return;
    h.refs -= 1;
    if (h.refs > 0) return;
    held.delete(key);
    idle.set(key, h.url);
    for (const [k, url] of idle) {
      if (idle.size <= THUMBS_IDLE_MAX) break;
      idle.delete(k);
      if (url) URL.revokeObjectURL(url);
    }
  };
  const readOnly = () => Promise.reject(new Error(t("In the HTML export, notes and tags are read-only.")));

  const tagsList = () =>
    all("SELECT t.id, t.name, t.color, (SELECT count(*) FROM notes.tag_links l WHERE l.tag_id = t.id) FROM notes.tags t ORDER BY t.name").map((r) => ({
      id: Number(r[0]),
      name: String(r[1]),
      color: String(r[2]),
      count: Number(r[3])
    }));

  // Local wall-clock time without zone (ADR 0088), stored as if UTC: without the `Z` in the CSV
  // file, like `LocalTimes` in the server.
  const wallTime = (iso: string) => iso.replace(/Z$/, "");
  const withLocalTimes = (row: ArtifactRow): ArtifactRow => {
    if (!row.localTimes) return row;
    const data = { ...row.data };
    for (const f of row.localTimes) if (typeof data[f] === "string") data[f] = wallTime(data[f] as string);
    return { ...row, data };
  };
  const cellText = (row: ArtifactRow, key: string): string => {
    switch (key) {
      case "ts": {
        const f = row.tsField ?? exp.descriptions.find((d) => d.id === row.descriptionId)?.primaryTime;
        return f && row.localTimes?.includes(f) ? wallTime(isoTime(row.ts)) : isoTime(row.ts);
      }
      case "description":
        return cat.get(row.descriptionId)?.title ?? row.descriptionId;
      case "path":
        return row.path;
      case "sha256":
        return row.sourceSha256;
      case "sourceRef":
        return row.sourceRef;
      case "error":
        return row.error ?? "";
      case "id":
        return String(row.id);
      case "summary":
        return summary(cat.get(row.descriptionId), row.data);
      default:
        return key.startsWith("p.") ? csvComposed(key, row) : csvDataText(row.data, key);
    }
  };
  // Like csv_escape in the server: formula prefixes (= + - @ Tab CR) get a ', plain numbers stay.
  const csvEscape = (raw: string) => {
    const t = raw.trim();
    const number = /^[0-9+\-.eE]+$/.test(t) && !Number.isNaN(Number(t));
    const s = /^[=+\-@\t\r]/.test(raw) && !number ? `'${raw}` : raw;
    return /[;"\n\r]/.test(s) ? `"${s.replace(/"/g, '""')}"` : s;
  };

  return refuseServerOnly({
    mode: "export",
    readOnly: true,
    async meta(): Promise<CaseMeta> {
      const counts = cat.derived
        ? new Map(stats.filter((s) => s.n > 0).map((s) => [s.descriptionId, s.n]))
        : new Map(all("SELECT description_id, count(*) FROM artifacts GROUP BY 1").map((r) => [String(r[0]), Number(r[1])]));
      const meta: Record<string, string> = {};
      for (const [k, v] of all("SELECT key, value FROM meta ORDER BY key")) meta[String(k)] = String(v);
      const [tmin, tmax] = one("SELECT (SELECT min(ts) FROM artifacts) / 1000000, (SELECT max(ts) FROM artifacts) / 1000000");
      return {
        name: exp.caseName,
        path: exp.caseFile,
        caseSha256: exp.caseSha256,
        caseSha256Pending: false,
        caseSha256Error: null,
        meta,
        skippedDescriptions: skippedFromMeta(meta),
        // Merged case: its sources, for the filter by source (as `/api/meta`).
        sources: sourcesFromMeta(meta),
        ftsFold: cat.ftsFold,
        descriptions: exp.descriptions.map((d) => ({ ...d, count: counts.get(d.id) ?? 0 })),
        groups: exp.groups,
        totals: {
          artifacts: cat.derived ? stats.reduce((a, s) => a + s.n, 0) : count("SELECT count(*) FROM artifacts"),
          sourceFiles: count("SELECT count(*) FROM source_files"),
          media: count("SELECT count(*) FROM media"),
          errors: cat.derived ? stats.reduce((a, s) => a + s.errors, 0) : count("SELECT count(*) FROM artifacts WHERE error IS NOT NULL")
        },
        timeMin: num(tmin ?? null),
        timeMax: num(tmax ?? null),
        notes: { available: !!n, readOnly: true, persistent: false, path: n ? "notes.json" : null, boundCase: n?.boundCase ?? null, warning: null },
        image: { available: false, path: null },
        store: { path: "media/", available: Object.values(exp.media).includes("file") },
        hashset: exp.hashset,
        author: "",
        mode: "export",
        session: "export",
        version: exp.version
      };
    },
    async tree(q) {
      const p = toParams(q);
      const wAll = artifactWhere(p, cat, { scope: false, range: true, columns: false, events: false });
      if (cat.derived && !withoutDedupe(artifactWhere(p, cat, { scope: false, range: false, columns: false, events: false })).clauses.length) {
        // Merge duplicates (schema 8): counter minus duplicates; like `tree_json`.
        const dedupe = hasDedupe(wAll);
        const w = dedupe && !withoutDedupe(wAll).clauses.length ? withoutDedupe(wAll) : wAll;
        const sub = (s: Stat) => (dedupe && !w.clauses.length ? [s.dup, s.dupDeleted] : [0, 0]);
        const items: Array<{ descriptionId: string; count: number; deleted: number; alerts?: number; duplicates?: number }> = [];
        const stored = !w.clauses.length && stats.every((x) => x.deleted !== null);
        const deleted = new Map<string, number>(
          stored ? [] : all(`SELECT a.description_id, count(*) FROM artifacts a WHERE ${[...w.clauses, DELETED].join(" AND ")} GROUP BY 1`, w.values).map((r) => [String(r[0]), Number(r[1])])
        );
        for (const s of stats.filter((x) => x.n > 0)) {
          const n = w.clauses.length ? count(`SELECT count(*) FROM artifacts a WHERE a.description_id = ? AND ${sqlOf(w)}`, [s.descriptionId, ...w.values]) : s.n - sub(s)[0];
          if (n > 0)
            items.push({ descriptionId: s.descriptionId, count: n, deleted: stored ? (s.deleted ?? 0) - sub(s)[1] : (deleted.get(s.descriptionId) ?? 0), ...(sub(s)[0] > 0 ? { duplicates: sub(s)[0] } : {}) });
        }
        return { items: addAlerts(wAll, items), ...kindCounts(wAll) };
      }
      const w = wAll;
      const items = addAlerts(
          w,
          all(`SELECT a.description_id, count(*), total(${DELETED}) FROM ${fromFor(sqlOf(w))} WHERE ${sqlOf(w)} GROUP BY 1 ORDER BY 1`, w.values).map((r) => ({ descriptionId: String(r[0]), count: Number(r[1]), deleted: Number(r[2]) }) as { descriptionId: string; count: number; deleted: number; alerts?: number })
        );
      return { items, ...kindCounts(w) };
    },
    async artifacts(q) {
      return artifactsPage(toParams(q), 200);
    },
    async folded(q) {
      // Like `folded_json` in the server.
      const p = toParams(q);
      if (p.dedupe !== "1" && p.fileOnce !== "1") return { folded: 0 };
      for (const k of ["offset", "limit", "sort", "includeTotal"]) delete p[k];
      const shown = artifactCount(p, artifactWhere(p, cat, ALL));
      const all = { ...p };
      delete all.dedupe;
      delete all.fileOnce;
      const total = artifactCount(all, artifactWhere(all, cat, ALL));
      return { folded: Math.max(0, total - shown), total };
    },
    async histogram(q) {
      const p = toParams(q);
      const b = intParam(p, "buckets", 36, 4, 400);
      const w = artifactWhere(p, cat, ALL);
      const h = histogram(fromFor(sqlOf(w)), "(a.ts / 1000000)", w, b);
      if (getParam(p, "trim") !== "1") return h;
      // Like `histogram_trimmed` in the server: outliers cut off in the same request.
      return trimHistogram(h, (from, to) => {
        const r = { ...p, from: String(from), to: String(to) };
        const wr = artifactWhere(r, cat, ALL);
        return histogram(fromFor(sqlOf(wr)), "(a.ts / 1000000)", wr, b);
      });
    },
    async values(q) {
      // Like `values_json` in the server.
      const p = toParams(q);
      const key = (p.column ?? "").trim();
      const none = (distinct: number | null) => ({ values: null, distinct });
      const col = key.startsWith("d.") || key.startsWith("c.") ? column(key) : null;
      if (!col) return none(null);
      for (const k of ["column", "sort", "offset", "limit", "includeTotal", `f.${key}`]) delete p[k];
      const w = artifactWhere(p, cat, ALL);
      if (artifactCount(p, w) > 200_000) return none(null);
      const rows = all(
        `SELECT v, n, count(*) OVER () FROM (SELECT coalesce(CAST(${col[0]} AS TEXT), '') AS v, count(*) AS n FROM ${fromFor(sqlOf(w), col[0])} WHERE ${sqlOf(w)} GROUP BY 1) ORDER BY n DESC, v LIMIT 25`,
        [...col[1], ...w.values]
      );
      const distinct = rows.length ? Number(rows[0][2]) : 0;
      return distinct > 25 ? none(distinct) : { values: rows.map((r) => ({ value: String(r[0]), count: Number(r[1]) })), distinct };
    },
    async recordByKey(key) {
      const r = one("SELECT MIN(id) FROM artifacts WHERE record_key = ?", [key]);
      const id = r.length ? r[0] : null;
      return typeof id === "number" ? id : null;
    },
    async duplicates(id) {
      // Like `duplicates_json` in the server.
      const limit = 1000;
      const rows = cat.dupGroups
        ? all(
            `SELECT ${ARTIFACT_COLS} FROM dup_groups g JOIN dup_groups m ON m.rep = g.rep JOIN artifacts a ON a.id = m.artifact_id JOIN source_files s ON s.id = a.source_file_id WHERE g.artifact_id = ? AND m.artifact_id <> ? ORDER BY m.ord LIMIT ?`,
            [id, id, limit + 1]
          )
        : all(
            `SELECT ${ARTIFACT_COLS} FROM artifacts o JOIN artifacts a ON a.description_id = o.description_id AND a.data = o.data JOIN source_files s ON s.id = a.source_file_id WHERE o.id = ? AND a.id <> ? ORDER BY a.id LIMIT ?`,
            [id, id, limit + 1]
          );
      const list = fillMedia(rows.slice(0, limit).map((r) => artifactRow(r, 0)));
      return { rows: list, hasMore: rows.length > limit };
    },
    async artifact(id): Promise<ArtifactDetail> {
      const r = one(`SELECT ${ARTIFACT_COLS} FROM ${FROM} WHERE a.id = ?`, [id]);
      if (!r.length) throw new Error(t("Not found"));
      const row = fillMedia([artifactRow(r, 0)])[0];
      const sf = one(
        "SELECT id, path, size, sha256, md5, mtime, ctime, atime, btime, inode, local_times, mtime_ms, ctime_ms, atime_ms, btime_ms, fn_mtime, fn_ctime, fn_atime, fn_btime, hash_note, hashed_bytes FROM source_files WHERE id = ?",
        [row.sourceFileId]
      );
      // Optional schema 12 values: only present ones go on the wire (like the server).
      const opt = (k: string, v: number | string | null) => (v === null || v === "" ? {} : { [k]: v });
      const d = cat.get(row.descriptionId);
      // Like `artifact_detail_json` in the server (ADR 0088): raw values, origin, extraction.
      const [rawValues, origin] = one("SELECT raw_values, origin FROM artifacts WHERE id = ?", [id]);
      const parsedRaw = rawValues === null || rawValues === undefined ? null : (() => { try { return parseJson(String(rawValues)) as Record<string, unknown>; } catch { return null; } })();
      const hasFiles = one("SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'description_files'")[0] === 1;
      const ex = hasFiles ? one("SELECT variant, uncovered, detail FROM description_files WHERE description_id = ? AND source_file_id = ?", [row.descriptionId, row.sourceFileId]) : [];
      const exDetail = (() => {
        try {
          return ex.length && ex[2] !== null ? (parseJson(String(ex[2])) as { error?: unknown; notes?: unknown }) : {};
        } catch {
          return {};
        }
      })();
      return {
        ...row,
        ...(parsedRaw ? { rawValues: parsedRaw } : {}),
        ...(origin === "wal" ? { origin: "wal" as const } : {}),
        extraction: ex.length
          ? {
              variant: ex[0] === null ? null : String(ex[0]),
              uncovered: Number(ex[1]) !== 0,
              error: typeof exDetail.error === "string" ? exDetail.error : null,
              notes: Array.isArray(exDetail.notes) ? exDetail.notes.map(String) : []
            }
          : null,
        sourceFile: {
          id: Number(sf[0]),
          path: String(sf[1]),
          size: Number(sf[2]),
          sha256: String(sf[3]),
          md5: String(sf[4]),
          mtime: num(sf[5]),
          ctime: num(sf[6]),
          atime: num(sf[7]),
          btime: num(sf[8]),
          inode: sf[9] === null ? null : String(sf[9]),
          localTimes: sf[10] === null || sf[10] === undefined ? [] : String(sf[10]).split(",").filter(Boolean),
          ...opt("mtimeMs", num(sf[11])),
          ...opt("ctimeMs", num(sf[12])),
          ...opt("atimeMs", num(sf[13])),
          ...opt("btimeMs", num(sf[14])),
          ...opt("fnMtime", num(sf[15])),
          ...opt("fnCtime", num(sf[16])),
          ...opt("fnAtime", num(sf[17])),
          ...opt("fnBtime", num(sf[18])),
          ...opt("hashNote", sf[19] === null || sf[19] === undefined ? null : String(sf[19])),
          ...opt("hashedBytes", num(sf[20]))
        },
        listHits: recordHits(row.recordKey),
        description: d
          ? { id: d.id, version: d.version, sha256: d.sha256, title: d.title, status: d.status, seed: d.seed, local: d.local ? "local" : null, excerpt: d.excerpt }
          : { id: row.descriptionId, missing: true },
        raw: { available: false, reason: t("Not available in the HTML export (no access to the image).") }
      };
    },
    async threads(q) {
      const p = toParams(q);
      const tq = threadQuery(p, cat, true);
      const values = [...tq.fromValues, ...tq.filter.values];
      const [total, messages] = one(`SELECT count(*), coalesce(sum(t.n), 0) FROM ${tq.from} WHERE ${sqlOf(tq.filter)}`, values);
      const allQ = threadQuery(p, cat, false);
      const allCount = count(`SELECT count(*) FROM ${allQ.from}`, allQ.fromValues);
      const [offset, limit] = paging(p, 500);
      const rows = all(`SELECT ${threadCols} FROM ${tq.from} WHERE ${sqlOf(tq.filter)} ORDER BY ${threadOrder(p, cat)} LIMIT ${limit} OFFSET ${offset}`, values).map(threadRow);
      const hq = threadQuery(without(p, ["from", "to"]), cat, true);
      const hist = histogram(hq.from, "(t.last_ts / 1000000)", { clauses: hq.filter.clauses, values: [...hq.fromValues, ...hq.filter.values] }, 36);
      return { total: includeTotal(p) ? Number(total) : -1, all: allCount, messages: Number(messages), offset, limit, hasMore: offset + rows.length < Number(total), rows, histogram: hist };
    },
    async thread(key) {
      const [d, t] = splitKey(key);
      return threadOne(d, t);
    },
    async messages(key, page) {
      // Like `thread_messages_json` in the server: paged, newest first.
      splitKey(key);
      const w = artifactWhere({ thread: key }, cat, ALL);
      const { around: aroundId, at, ...rest } = page;
      const [requested, limit] = paging(toParams(rest), 300);
      const total = count(`SELECT count(*) FROM ${FROM} WHERE ${sqlOf(w)}`, w.values);
      const order = "ORDER BY a.ts IS NULL DESC, a.ts DESC, a.id DESC";
      // `around`: start the page a few messages before this one (like `thread_messages_json`).
      let offset = requested;
      let focus: number | null = null;
      // `at`: the oldest message at or after this time, after the newest message the newest one.
      let around = aroundId;
      if (at !== undefined) {
        const hit = all(`SELECT a.id FROM ${FROM} WHERE ${sqlOf(w)} AND a.ts >= ? ORDER BY a.ts, a.id LIMIT 1`, [...w.values, Math.trunc(at) * 1e6]);
        around = hit.length ? Number(hit[0][0]) : Number(all(`SELECT a.id FROM ${FROM} WHERE ${sqlOf(w)} ${order} LIMIT 1`, w.values)[0]?.[0] ?? -1);
      }
      if (around !== undefined) {
        const pos = all(`SELECT a.id FROM ${FROM} WHERE ${sqlOf(w)} ${order}`, w.values).findIndex((r) => Number(r[0]) === around);
        if (pos >= 0) {
          focus = around;
          offset = Math.max(0, pos - Math.min(50, Math.floor(limit / 6)));
        }
      }
      const rows = fillMedia(all(`SELECT ${ARTIFACT_COLS} FROM ${FROM} WHERE ${sqlOf(w)} ${order} LIMIT ? OFFSET ?`, [...w.values, limit, offset]).map((r) => artifactRow(r, 0)));
      return { messages: rows, total, offset, limit, hasMore: offset + rows.length < total, focus };
    },
    async attachments(key, page) {
      // Like `thread_attachments_json` in the server: paged by message with media, newest first.
      splitKey(key);
      const w = artifactWhere({ thread: key }, cat, ALL);
      const [offset, limit] = paging(toParams(page), 60);
      const withMedia = `${sqlOf(w)} AND EXISTS (SELECT 1 FROM artifact_media am WHERE am.artifact_id = a.id)`;
      const messages = count(`SELECT count(*) FROM ${FROM} WHERE ${withMedia}`, w.values);
      const rows = fillMedia(
        all(`SELECT ${ARTIFACT_COLS} FROM ${FROM} WHERE ${withMedia} ORDER BY a.ts IS NULL DESC, a.ts DESC, a.id DESC LIMIT ? OFFSET ?`, [...w.values, limit, offset]).map((r) => artifactRow(r, 0))
      );
      const attachments: MediaRef[] = [];
      for (const r of rows) for (const m of r.media) attachments.push({ ...m, artifactId: r.id, ts: r.ts });
      return { attachments, messages, offset, limit, hasMore: offset + rows.length < messages };
    },
    async locations(q) {
      const p = toParams(q);
      const scope = scopeIds(p, cat);
      const w = artifactWhere(p, cat, { scope: false, range: true, columns: true, events: false });
      if (cat.derived) {
        // Map points from `locations` (schema 5); like `locations_derived` in the server.
        const maps = cat.idsWhere((d) => !!d.views?.map && (!scope || scope.includes(d.id)));
        if (!maps.length) return { points: [], totalIsLowerBound: false, total: 0 };
        const clauses: string[] = [];
        const values: Bind[] = [];
        if (scope) {
          clauses.push(`g.description_id IN (${placeholders(maps.length)})`);
          values.push(...maps);
        }
        let from = "locations g";
        if (w.clauses.length) {
          clauses.push(sqlOf(w));
          values.push(...w.values);
          from = refs(sqlOf(w), "s") ? "locations g JOIN artifacts a ON a.id = g.artifact_id JOIN source_files s ON s.id = a.source_file_id" : "locations g JOIN artifacts a ON a.id = g.artifact_id";
        }
        const where = clauses.length ? clauses.join(" AND ") : "1=1";
        const points = all(`SELECT g.artifact_id, g.lat, g.lon, g.t, g.label, g.description_id FROM ${from} WHERE ${where} ORDER BY g.t IS NULL, g.t, g.artifact_id LIMIT 20000`, values).map((r) => ({
          id: Number(r[0]),
          lat: Number(r[1]),
          lon: Number(r[2]),
          time: num(r[3]),
          label: r[4] === null ? null : String(r[4]),
          descriptionId: String(r[5])
        }));
        const truncated = points.length >= 20000;
        // Real number of points, like the server (`total`).
        const total = truncated ? count(`SELECT count(*) FROM ${from} WHERE ${where}`, values) : points.length;
        return { points: addPointSources(points), totalIsLowerBound: truncated, total };
      }
      const parts: string[] = [];
      const values: Bind[] = [];
      for (const d of cat.descs) {
        const m = d.views?.map;
        if (!m) continue;
        if (scope && !scope.includes(d.id)) continue;
        let label = "NULL";
        values.push(jpath(m.lat), jpath(m.lon));
        if (m.label) {
          values.push(jpath(m.label));
          label = "CAST(json_extract(a.data, ?) AS TEXT)";
        }
        parts.push(
          `SELECT a.id AS id, CAST(json_extract(a.data, ?) AS REAL) AS lat, CAST(json_extract(a.data, ?) AS REAL) AS lon, a.ts / 1000000 AS t, ${label} AS label, a.description_id AS d ` +
            `FROM ${FROM} WHERE a.description_id = ? AND ${sqlOf(w)} AND json_type(a.data, ?) IN ('integer', 'real') AND json_type(a.data, ?) IN ('integer', 'real')`
        );
        values.push(d.id, ...w.values, jpath(m.lat), jpath(m.lon));
      }
      if (!parts.length) return { points: [], totalIsLowerBound: false, total: 0 };
      const union = `(${parts.join(" UNION ALL ")}) WHERE lat BETWEEN -90 AND 90 AND lon BETWEEN -180 AND 180`;
      const points = all(`SELECT id, lat, lon, t, label, d FROM ${union} ORDER BY t IS NULL, t, id LIMIT 20000`, values).map((r) => ({
        id: Number(r[0]),
        lat: Number(r[1]),
        lon: Number(r[2]),
        time: num(r[3]),
        label: r[4] === null ? null : String(r[4]),
        descriptionId: String(r[5])
      }));
      const truncated = points.length >= 20000;
      const total = truncated ? count(`SELECT count(*) FROM ${union}`, values) : points.length;
      return { points: addPointSources(points), totalIsLowerBound: truncated, total };
    },
    async events(q) {
      const p = toParams(q);
      const [offset0, limit0] = paging(p, 200);
      const withTotal = includeTotal(p);
      const take = withTotal ? limit0 : limit0 + 1;
      const page = (events: Array<[number, string, number]>, total: number) => {
        const hasMore = withTotal ? offset0 + events.length < total : events.length > limit0;
        const shown = events.slice(0, limit0);
        const byId = rowsByIds(shown.map((e) => e[0]));
        const rows = shown.flatMap(([id, field, t]) => {
          const r = byId.get(id);
          return r ? [{ ...r, field, t }] : [];
        });
        return { total, offset: offset0, limit: limit0, hasMore, rows };
      };
      if (cat.derived) {
        // Events from `events` (schema 5); like `events_derived` in the server.
        const [order, ov] = eventsOrder(p, cat);
        const ev = eventsDerived(p, cat, fields, true, true, order);
        const events = all(`SELECT e.artifact_id, e.f, e.t FROM ${ev.from} WHERE ${ev.where} ORDER BY ${order} LIMIT ${take} OFFSET ${offset0}`, [...ev.values, ...ov]).map(
          (r) => [Number(r[0]), fieldName.get(Number(r[1])) ?? "", Number(r[2])] as [number, string, number]
        );
        let total = -1;
        if (withTotal) {
          const unranged = !hasRange(p) && !getParam(p, "f.ts");
          const c = eventsDerived(p, cat, fields, true, true);
          if (c.simple && unranged) {
            const scope = scopeIds(p, cat);
            const label = getParam(p, "f.field")?.replace(/[A-Z]/g, (x) => x.toLowerCase()) ?? null;
            total = fields
              .filter((f) => (!scope || scope.includes(f.descriptionId)) && (label === null || f.label.replace(/[A-Z]/g, (x) => x.toLowerCase()).includes(label)))
              .reduce((a, f) => a + f.n, 0);
          } else total = count(`SELECT count(*) FROM ${c.from} WHERE ${c.where}`, c.values);
        }
        return page(events, total);
      }
      const [union, uv] = eventsUnion(p, cat);
      const range = eventsRange(p, cat);
      const [order, ov] = orderBy(p, true, cat);
      const values = [...uv, ...range.values];
      const total = withTotal ? count(`SELECT count(*) FROM ${union} WHERE ${sqlOf(range)}`, values) : -1;
      const join = refs(order, "a") || refs(order, "s") ? " JOIN artifacts a ON a.id = e.id JOIN source_files s ON s.id = a.source_file_id" : "";
      const events = all(`SELECT e.id, e.field, e.t FROM ${union}${join} WHERE ${sqlOf(range)} ORDER BY ${order} LIMIT ${take} OFFSET ${offset0}`, [...values, ...ov]).map(
        (r) => [Number(r[0]), String(r[1]), Number(r[2])] as [number, string, number]
      );
      return page(events, total);
    },
    async lanes(q) {
      const p = toParams(q);
      if (cat.derived) {
        // Lanes from `events` (schema 5); same counts as the time series in the server.
        const ev = eventsDerived(without(p, ["from", "to", "f.ts"]), cat, fields, false, false);
        const [min] = one(`SELECT e.t FROM ${ev.from} WHERE ${ev.where} ORDER BY e.t ASC LIMIT 1`, ev.values);
        const [max] = one(`SELECT e.t FROM ${ev.from} WHERE ${ev.where} ORDER BY e.t DESC LIMIT 1`, ev.values);
        const from = lanesBound(p, "from") ?? num(min ?? null) ?? 0;
        const to = lanesBound(p, "to") ?? (max === null || max === undefined ? null : Number(max) + 1) ?? 1;
        const buckets = intParam(p, "buckets", 120, 10, 600);
        const span = Math.max(to - from, 1);
        const lanes: Record<string, number[]> = {};
        for (const [d, b, c] of all(
          `SELECT ef.description_id, ((e.t - CAST(? AS INTEGER)) * ${buckets}) / CAST(? AS INTEGER) AS b, count(*) FROM ${ev.from} JOIN event_fields ef ON ef.id = e.f WHERE ${ev.where} AND e.t >= ? AND e.t < ? GROUP BY 1, 2 ORDER BY 1, 2`,
          [from, span, ...ev.values, from, to]
        )) {
          const g = cat.get(String(d))?.group ?? "other";
          const arr = (lanes[g] ??= new Array(buckets).fill(0) as number[]);
          const i = Number(b);
          if (i >= 0 && i < buckets) arr[i] += Number(c);
        }
        return { from, to, buckets, min: num(min ?? null), max: num(max ?? null), lanes };
      }
      const [union, uv] = eventsUnion(without(p, ["from", "to", "f.ts"]), cat);
      const [min, max] = one(`SELECT min(e.t), max(e.t) FROM ${union}`, uv);
      const from = lanesBound(p, "from") ?? num(min ?? null) ?? 0;
      const to = lanesBound(p, "to") ?? (max === null || max === undefined ? null : Number(max) + 1) ?? 1;
      const buckets = intParam(p, "buckets", 120, 10, 600);
      const span = Math.max(to - from, 1);
      const lanes: Record<string, number[]> = {};
      for (const [d, b, c] of all(
        `SELECT a.description_id, ((e.t - CAST(? AS INTEGER)) * ${buckets}) / CAST(? AS INTEGER) AS b, count(*) FROM ${union} JOIN artifacts a ON a.id = e.id WHERE e.t >= ? AND e.t < ? GROUP BY 1, 2`,
        [from, span, ...uv, from, to]
      )) {
        const g = cat.get(String(d))?.group ?? "other";
        const arr = (lanes[g] ??= new Array(buckets).fill(0) as number[]);
        const i = Number(b);
        if (i >= 0 && i < buckets) arr[i] += Number(c);
      }
      return { from, to, buckets, min: num(min ?? null), max: num(max ?? null), lanes };
    },
    async timeline(q) {
      const p = toParams(q);
      // Like the server: any other value is an error (400 there), not a silent daily grid.
      if (p.bucket !== undefined && p.bucket !== "hour" && p.bucket !== "day") throw new Error(t("bucket: hour or day"));
      const bucket = p.bucket === "hour" ? "hour" : "day";
      const b = bucket === "hour" ? 3_600_000 : 86_400_000;
      if (cat.derived) {
        const ev = eventsDerived(p, cat, fields, true, true);
        const rows = all(
          `SELECT ((e.t - ((e.t % ${b}) + ${b}) % ${b})) AS bt, ef.description_id, count(*) FROM ${ev.from} JOIN event_fields ef ON ef.id = e.f WHERE ${ev.where} GROUP BY 1, 2 ORDER BY 1, 2`,
          ev.values
        ).map((r) => ({ t: Number(r[0]), descriptionId: String(r[1]), count: Number(r[2]) }));
        return { bucket, rows };
      }
      const [union, uv] = eventsUnion(without(p, ["from", "to"]), cat);
      const range = eventsRange(p, cat);
      const rows = all(
        `SELECT ((e.t - ((e.t % ${b}) + ${b}) % ${b})) AS bt, a.description_id, count(*) FROM ${union} JOIN artifacts a ON a.id = e.id WHERE ${sqlOf(range)} GROUP BY 1, 2 ORDER BY 1, 2`,
        [...uv, ...range.values]
      ).map((r) => ({ t: Number(r[0]), descriptionId: String(r[1]), count: Number(r[2]) }));
      return { bucket, rows };
    },
    async tags() {
      return { tags: tagsList() };
    },
    createTag: readOnly,
    deleteTag: readOnly,
    setTag: readOnly,
    async notes(target) {
      return {
        // Older exports without `tagId`: tag "Kommentar" without assignment (display only).
        notes: all(
          "SELECT n.id, n.target, n.text, n.author, n.created_at, n.tag_id, t.name, t.color FROM notes.notes n LEFT JOIN notes.tags t ON t.id = n.tag_id WHERE n.target = ? ORDER BY n.created_at, n.id",
          [target]
        ).map((r) => ({
          id: Number(r[0]),
          target: String(r[1]),
          text: String(r[2]),
          author: String(r[3]),
          createdAt: Number(r[4]),
          tagId: r[5] == null ? 0 : Number(r[5]),
          tagName: r[6] == null ? "Comment" : String(r[6]),
          tagColor: r[7] == null ? "#6b7280" : String(r[7])
        }))
      };
    },
    addNote: readOnly,
    addNotes: readOnly,
    deleteNote: readOnly,
    setBookmark: readOnly,
    async unblur() {
      return unblur;
    },
    async setUnblur(change) {
      const images = new Set(unblur.images);
      if (change.image) {
        if (exp.media[change.image] === "blocked") throw new Error(t("Hash set match: reveal blocked"));
        if (change.on ?? true) images.add(change.image);
        else images.delete(change.image);
      }
      unblur = { all: change.all ?? unblur.all, images: [...images] };
      return unblur;
    },
    async reports() {
      return { reports: [] };
    },
    createReport: readOnly,
    deleteReport: readOnly,
    reportUrl: () => "#",
    async activity() {
      return { activity: [] };
    },
    async files(dir, q, page) {
      return filesListing(dir, q, page);
    },
    async fileVersions(path) {
      return fileVersions(path);
    },
    async folderCounts(parent, q) {
      return folderCounts(parent, q);
    },
    fileContentUrl: (path) => {
      const sha = fileIndex().byPath.get(path.replace(/^\/+|\/+$/g, ""))?.media;
      return sha && mediaState(sha) === "file" ? exportMediaUrl(sha) : "#";
    },
    async relations(q, r) {
      return view(relGraph(q, r).graph, r);
    },
    async relationEvidence(q, r) {
      if (r.ids?.length !== 2) throw new Error(t("A connection needs two entities"));
      const { base, graph } = relGraph(q, r);
      const offset = typeof r.offset === "number" && Number.isInteger(r.offset) && r.offset >= 0 ? r.offset : 0;
      const limit = Math.min(EVIDENCE_MAX, Math.max(1, typeof r.limit === "number" && Number.isInteger(r.limit) && r.limit >= 0 ? r.limit : 50));
      const page = evidence(graph, base, r.ids[0]!, r.ids[1]!, r.kind ?? null, offset, limit);
      const data = new Map<number, [string, Record<string, unknown>]>();
      if (page.rows.length) {
        for (const row of all(`SELECT a.id, a.description_id, a.data FROM artifacts a WHERE a.id IN (${placeholders(page.rows.length)})`, page.rows.map((x) => x.id))) {
          let d: Record<string, unknown> | null = null;
          try {
            d = parseJson(String(row[2])) as Record<string, unknown>;
          } catch {
            // like the server: no content without readable JSON
          }
          data.set(Number(row[0]), [String(row[1]), d as Record<string, unknown>]);
        }
      }
      return {
        total: page.total,
        offset,
        limit,
        rows: page.rows.map((x) => ({ id: x.id, ts: x.ts, kind: x.kind, dir: x.dir, descriptionId: data.get(x.id)?.[0] ?? "", thread: x.thread, data: data.get(x.id)?.[1] ?? (null as unknown as Record<string, unknown>) })),
        kinds: page.kinds,
        threads: page.threads
      };
    },
    async relationCuration() {
      return n?.relations ?? { entities: [], merges: [], hidden: [] };
    },
    curateRelation: readOnly,
    // Lists and hits come from the export (without entries); creating and matching only in the viewer.
    async lists() {
      return { lists: (n?.lists ?? []).map((l) => ({ ...l })), caseSha256: exp.caseSha256 };
    },
    createList: readOnly,
    updateList: readOnly,
    deleteList: readOnly,
    replaceListEntries: readOnly,
    matchList: readOnly,
    async listMatches(id, limit = 200) {
      const list = n?.lists?.find((l) => l.id === id);
      if (!list) throw new Error(t("List not found"));
      const lim = Math.min(2000, Math.max(1, limit));
      const rows = all(
        "SELECT v.value, max(v.category), max(v.label), sum(v.files), sum(v.records), min(v.distance) FROM ( " +
          "SELECT value, category, label, count(DISTINCT sha256) AS files, 0 AS records, min(distance) AS distance FROM notes.list_file_hits WHERE list_id = ? GROUP BY value " +
          "UNION ALL SELECT value, category, NULL, 0, count(DISTINCT record_key), min(distance) FROM notes.list_hits WHERE list_id = ? GROUP BY value " +
          ") v GROUP BY v.value ORDER BY sum(v.records) DESC, sum(v.files) DESC, v.value LIMIT ?",
        [id, id, lim + 1]
      );
      const truncated = rows.length > lim;
      const matches: ListMatch[] = rows.slice(0, lim).map((r, i) => ({
        value: String(r[0]),
        category: r[1] === null ? null : String(r[1]),
        label: r[2] === null ? null : String(r[2]),
        files: Number(r[3]),
        records: Number(r[4]),
        minDistance: num(r[5]),
        samples:
          i < 100
            ? all(
                `SELECT a.id, a.description_id, a.ts / 1000000, a.source_ref, s.path FROM ${FROM} WHERE a.record_key IN (SELECT lh.record_key FROM notes.list_hits lh WHERE lh.list_id = ? AND lh.value = ?) ORDER BY a.ts IS NULL, a.ts DESC, a.id LIMIT 5`,
                [id, String(r[0])]
              ).map((s) => ({ id: Number(s[0]), descriptionId: String(s[1]), title: cat.get(String(s[1]))?.title ?? null, ts: num(s[2]), path: String(s[4]), deleted: String(s[3]).startsWith("recovered:") }))
            : undefined
      }));
      return { list, matches, truncated };
    },
    async similarity() {
      return { state: "missing", images: 0, indexed: 0, failed: 0, inCaseFile: false, canCompute: false, progress: null };
    },
    computeSimilarity: readOnly,
    async copies(sha) {
      const locations = all(
        "SELECT a.id, a.description_id, am.field, s.path, a.ts / 1000000, a.source_ref, a.record_key, a.local_times, a.ts_field FROM artifact_media am JOIN artifacts a ON a.id = am.artifact_id " +
          "JOIN source_files s ON s.id = a.source_file_id WHERE am.media_sha256 = ? ORDER BY s.path, a.id LIMIT 500",
        [sha]
      ).map((r) => ({
        id: Number(r[0]),
        descriptionId: String(r[1]),
        title: cat.get(String(r[1]))?.title ?? null,
        field: String(r[2]),
        path: String(r[3]),
        ts: r[4] === null ? null : Number(r[4]),
        deleted: String(r[5]).startsWith("recovered:"),
        recordKey: r[6] === null ? null : String(r[6]),
        ...(r[7] ? { localTimes: String(r[7]).split(",").filter(Boolean) } : {}),
        ...(r[8] ? { tsField: String(r[8]) } : {})
      }));
      const [total] = one("SELECT count(*) FROM artifact_media WHERE media_sha256 = ?", [sha]);
      return { sha256: sha, locations, locationsTotal: Number(total), nearlySame: [], similar: [], indexed: false, index: 0 };
    },
    // Without a similarity index all stacks are "the same file" (like the server without index).
    async stackCounts(q, _mode, keys) {
      const list = [...new Set(keys.map((k) => k.trim().toLowerCase()).filter((k) => /^[0-9a-f]{64}$/.test(k)))].slice(0, 500);
      const p = toParams(q);
      const w = artifactWhere(p, cat, ALL);
      const sets = new Map<string, Set<number>>();
      for (let i = 0; i < list.length; i += 400) {
        const chunk = list.slice(i, i + 400);
        for (const r of all(`SELECT DISTINCT am.media_sha256, a.id FROM ${fromFor(sqlOf(w))} JOIN artifact_media am ON am.artifact_id = a.id WHERE ${sqlOf(w)} AND am.media_sha256 IN (${placeholders(chunk.length)})`, [...w.values, ...chunk])) {
          const s = sets.get(String(r[0])) ?? new Set<number>();
          s.add(Number(r[1]));
          sets.set(String(r[0]), s);
        }
      }
      const counts: Record<string, number> = {};
      for (const k of list) counts[k] = sets.get(k)?.size ?? 0;
      return { counts };
    },
    async downloadCsv(q, columns) {
      const p = { ...toParams(q), limit: "5000" };
      const lines = [columns.map((c) => csvEscape(c.label)).join(";")];
      for (let offset = 0; ; offset += 5000) {
        const page = artifactsPage({ ...p, offset: String(offset) }, 5000);
        // "duplicates": like `write_csv` in the server (ADR 0072).
        for (const r of page.rows.map(withLocalTimes)) lines.push(columns.map((c) => (c.key === "duplicates" ? String(r.duplicateCount ?? "") : csvEscape(cellText(r, c.key)))).join(";"));
        if (offset + 5000 >= page.total) break;
      }
      const blob = new Blob(["﻿" + lines.join("\r\n") + "\r\n"], { type: "text/csv;charset=utf-8" });
      const a = document.createElement("a");
      a.href = URL.createObjectURL(blob);
      a.download = "flown6-export.csv";
      a.click();
      window.setTimeout(() => URL.revokeObjectURL(a.href), 5000);
    },
    mediaUrl: (m) => (mediaState(m.sha256) === "file" ? exportMediaUrl(m.sha256) : null),
    async thumbUrl(m) {
      if (m.blocked || mediaState(m.sha256) === "blocked") return null;
      return acquireThumb(m.sha256, () => one("SELECT thumb FROM media WHERE sha256 = ?", [m.sha256])[0]);
    },
    async frameUrl(m, i) {
      if (m.blocked || mediaState(m.sha256) === "blocked" || schema < 9) return null;
      return acquireThumb(`${m.sha256}#${i}`, () => one("SELECT jpeg FROM video_frames WHERE sha256 = ? AND idx = ?", [m.sha256, i])[0]);
    },
    releaseThumb(m, i) {
      // Same conditions as above: where no URL was counted, none is returned either.
      if (m.blocked || mediaState(m.sha256) === "blocked") return;
      if (i === undefined) releaseThumbKey(m.sha256);
      else if (schema >= 9) releaseThumbKey(`${m.sha256}#${i}`);
    }
  });
}
