/**
 * Pure, read-only reader for the SQLite file format (version 3).
 *
 * No DOM, no React, no dependencies: all reading goes exclusively
 * through a `ReadRange` function (in the browser, HTTP range requests on the content route),
 * page by page and with a cache — even very large databases are
 * never loaded in full.
 *
 * The file is an exhibit and may be damaged or crafted: all
 * offsets and lengths are checked against page and file bounds, cycles in
 * tree and overflow chains are detected, and the work per call is bounded. Errors
 * come as `SqliteFormatError` with a display message.
 *
 * Deliberately NOT supported: -wal/-journal contents, WITHOUT ROWID and
 * virtual tables, index trees, deleted records (freelist, free
 * page space), encrypted databases, SQL evaluation (views).
 */

export type ReadRange = (offset: number, length: number, signal?: AbortSignal) => Promise<Uint8Array>;

export type SqliteErrorCode =
  /** The file has no bytes. */
  | "empty"
  /** Header „SQLite format 3“ is missing. */
  | "not-sqlite"
  /** A required page lies beyond the end of the file. */
  | "truncated"
  /** Structure contradicts the file format. */
  | "damaged"
  /** Safety limit reached (pages, depth, loops). */
  | "limit"
  /** This reader cannot show the object as rows. */
  | "not-displayable";

export type SqliteErrorParams = Record<string, string | number>;

export class SqliteFormatError extends Error {
  readonly code: SqliteErrorCode;
  /** English text with `{name}` placeholders; the viewer translates it (`sqliteErrorText`). */
  readonly template: string;
  readonly params: SqliteErrorParams;

  constructor(code: SqliteErrorCode, template: string, params: SqliteErrorParams = {}) {
    super(template.replace(/\{(\w+)\}/g, (all, name: string) => (name in params ? String(params[name]) : all)));
    this.name = "SqliteFormatError";
    this.code = code;
    this.template = template;
    this.params = params;
  }
}

export type SqliteTextEncoding = "UTF-8" | "UTF-16LE" | "UTF-16BE";

export interface SqliteHeader {
  pageSize: number;
  /** Reserved bytes at the end of each page. */
  reservedBytes: number;
  usableSize: number;
  writeVersion: number;
  readVersion: number;
  /** Write or read version 2 = journal mode WAL. */
  walMode: boolean;
  textEncoding: SqliteTextEncoding;
  /** Page count from the header; `null` if the header value is not valid. */
  declaredPageCount: number | null;
  /** Page count that pointers are checked against (file size before header value). */
  pageCount: number | null;
  fileSize: number | null;
  changeCounter: number;
  freelistPages: number;
  schemaCookie: number;
  schemaFormat: number;
  userVersion: number;
  applicationId: number;
  /** Version of the library that last wrote the file (e.g. „3.45.1“). */
  sqliteVersion: string | null;
  /** Notes for the display (WAL, size mismatch, …). */
  warnings: string[];
}

export interface SqliteColumn {
  name: string;
  declaredType: string;
  /** INTEGER PRIMARY KEY: the value is not stored in the record; it is the rowid. */
  rowidAlias: boolean;
  /** Column with REAL affinity: values stored as integers are floating-point numbers. */
  realAffinity: boolean;
}

export type SqliteObjectType = "table" | "index" | "view" | "trigger";

export interface SqliteObject {
  type: SqliteObjectType;
  name: string;
  tableName: string;
  rootPage: number;
  sql: string | null;
  /** Name starts with `sqlite_`. */
  system: boolean;
  /** Stored columns derived from the CREATE text (empty = not derivable). */
  columns: SqliteColumn[];
  withoutRowid: boolean;
  virtual: boolean;
  /** `true` if `readRows` can return rows. */
  readable: boolean;
  /** Reason if not readable (display text). */
  unreadableReason: string | null;
}

export type SqliteValue =
  | { kind: "null" }
  /** Decimal text, also for 64-bit values without loss of precision. */
  | { kind: "integer"; text: string }
  | { kind: "real"; value: number }
  | { kind: "text"; text: string; byteLength: number; truncatedBytes: number }
  /** `hex` = the first `shownBytes` bytes. */
  | { kind: "blob"; hex: string; byteLength: number; shownBytes: number }
  /** Record has fewer values than columns (column added later → default value). */
  | { kind: "missing" }
  /** Value lies beyond the per-row read limit. */
  | { kind: "unavailable" };

export interface SqliteRow {
  /** rowid as decimal text. */
  rowid: string;
  values: SqliteValue[];
  /** Record not readable (damaged); `values` is then empty. */
  error?: string;
  /** The reader error behind `error` (for a translated display). */
  failure?: SqliteFormatError;
}

export interface SqliteRowsPage {
  columns: string[];
  rows: SqliteRow[];
  /** `true` once the table has been read to the end. */
  done: boolean;
  /** For the next call (`cursor`); `null` when `done`. */
  nextCursor: string | null;
  /** Number of truncated or unread cells on this page. */
  truncatedCells: number;
}

export interface SqliteReadRowsOptions {
  /** Maximum number of rows (1–1000, default 100). */
  limit?: number;
  /** `nextCursor` of the previous call. */
  cursor?: string | null;
  /** Equivalent to `cursor`: only rows with a greater rowid. */
  afterRowId?: string | bigint | null;
  signal?: AbortSignal;
}

export interface SqliteOpenOptions {
  /** File size if known; a function is queried after the first read. */
  fileSize?: number | null | (() => number | null);
  signal?: AbortSignal;
  /** Read at most this many bytes per TEXT cell (default 64 KiB). */
  maxCellBytes?: number;
  /** Read at most this many payload bytes per row (default 256 KiB). */
  maxRowBytes?: number;
  /** Maximum number of read requests per call (default 2000). */
  maxRequestsPerCall?: number;
}

export interface SqliteDatabase {
  header: SqliteHeader;
  /** Tables, indexes, views, triggers; first the catalog `sqlite_schema` itself. */
  objects: SqliteObject[];
  readRows(table: SqliteObject | string, options?: SqliteReadRowsOptions): Promise<SqliteRowsPage>;
}

export const SQLITE_WAL_HINT =
  "Journal mode WAL: changes that exist only in the -wal file are not shown in this view";
export const SQLITE_UNREADABLE_HINT = "cannot be displayed (WITHOUT ROWID / virtual table)";

const MAGIC = "SQLite format 3\u0000";
const DEFAULT_MAX_CELL_BYTES = 64 * 1024;
const DEFAULT_MAX_ROW_BYTES = 256 * 1024;
const DEFAULT_MAX_REQUESTS = 2000;
const BLOB_PREVIEW_BYTES = 256;
const MAX_TREE_DEPTH = 40;
const MAX_LEAVES_PER_CALL = 100_000;
const MAX_SCHEMA_OBJECTS = 20_000;
/** SQLite's own upper bound (`SQLITE_MAX_COLUMN` can be set at most this high). */
const MAX_COLUMNS = 32_767;
/** Maximum number of values per call: very wide rows end the step earlier (the caller continues). */
const MAX_VALUES_PER_CALL = 200_000;
const CACHE_BYTES = 8 * 1024 * 1024;
const CACHE_MAX_PAGES = 256;
/** Adjacent pages are fetched in one request up to this size. */
const BUNDLE_BYTES = 32 * 1024;
const FIRST_READ_BYTES = 4096;

const PAGE_TABLE_INTERIOR = 0x05;
const PAGE_TABLE_LEAF = 0x0d;
const PAGE_INDEX_INTERIOR = 0x02;
const PAGE_INDEX_LEAF = 0x0a;

interface Budget {
  remaining: number;
}

function u16(buffer: Uint8Array, offset: number): number {
  return (buffer[offset]! << 8) | buffer[offset + 1]!;
}

function u32(buffer: Uint8Array, offset: number): number {
  return buffer[offset]! * 0x1000000 + ((buffer[offset + 1]! << 16) | (buffer[offset + 2]! << 8) | buffer[offset + 3]!);
}

function i32(buffer: Uint8Array, offset: number): number {
  return u32(buffer, offset) | 0;
}

/** Varint (1–9 bytes, big-endian); returns the value (signed 64 bit) and the next position. */
function readVarint(buffer: Uint8Array, position: number, end: number): [bigint, number] {
  let result = 0n;
  for (let index = 0; index < 9; index += 1) {
    if (position + index >= end) {
      throw new SqliteFormatError("damaged", "Damaged page: varint extends past the boundary.");
    }
    const byte = buffer[position + index]!;
    if (index === 8) {
      result = (result << 8n) | BigInt(byte);
      return [BigInt.asIntN(64, result), position + 9];
    }
    result = (result << 7n) | BigInt(byte & 0x7f);
    if ((byte & 0x80) === 0) return [result, position + index + 1];
  }
  /* c8 ignore next */
  throw new SqliteFormatError("damaged", "Damaged page: varint not readable.");
}

function toHex(bytes: Uint8Array): string {
  let hex = "";
  for (const byte of bytes) hex += byte.toString(16).padStart(2, "0");
  return hex;
}

// ---------------------------------------------------------------------------
// CREATE TABLE → columns
// ---------------------------------------------------------------------------

/** Skips a string, quoted identifier or comment at `index`; -1 = none of these. */
function skipQuotedOrComment(sql: string, index: number): number {
  const char = sql[index];
  if (char === "'" || char === '"' || char === "`") {
    let position = index + 1;
    while (position < sql.length) {
      if (sql[position] === char) {
        if (sql[position + 1] === char) {
          position += 2;
          continue;
        }
        return position + 1;
      }
      position += 1;
    }
    return sql.length;
  }
  if (char === "[") {
    const close = sql.indexOf("]", index + 1);
    return close === -1 ? sql.length : close + 1;
  }
  if (char === "-" && sql[index + 1] === "-") {
    const newline = sql.indexOf("\n", index + 2);
    return newline === -1 ? sql.length : newline + 1;
  }
  if (char === "/" && sql[index + 1] === "*") {
    const close = sql.indexOf("*/", index + 2);
    return close === -1 ? sql.length : close + 2;
  }
  return -1;
}

function isComment(sql: string, index: number): boolean {
  return (sql[index] === "-" && sql[index + 1] === "-") || (sql[index] === "/" && sql[index + 1] === "*");
}

/** Splits the parenthesised body of CREATE TABLE at top-level commas; comments are dropped. */
function splitCreateBody(sql: string): { segments: string[]; tail: string } | null {
  let index = 0;
  while (index < sql.length && sql[index] !== "(") {
    const skipped = skipQuotedOrComment(sql, index);
    index = skipped === -1 ? index + 1 : skipped;
  }
  if (index >= sql.length) return null;
  index += 1;
  const segments: string[] = [];
  let current = "";
  let depth = 1;
  while (index < sql.length) {
    const skipped = skipQuotedOrComment(sql, index);
    if (skipped !== -1) {
      current += isComment(sql, index) ? " " : sql.slice(index, skipped);
      index = skipped;
      continue;
    }
    const char = sql[index]!;
    if (char === "(") depth += 1;
    if (char === ")") {
      depth -= 1;
      if (depth === 0) {
        segments.push(current);
        return { segments, tail: sql.slice(index + 1) };
      }
    }
    if (char === "," && depth === 1) {
      segments.push(current);
      current = "";
    } else {
      current += char;
    }
    index += 1;
  }
  return null;
}

function unquoteIdentifier(token: string): string {
  const first = token[0];
  if (first === '"' || first === "`" || first === "'") {
    const inner = token.endsWith(first) && token.length >= 2 ? token.slice(1, -1) : token.slice(1);
    return inner.split(first + first).join(first);
  }
  if (first === "[") return token.endsWith("]") ? token.slice(1, -1) : token.slice(1);
  return token;
}

/** First word of a section (identifier, possibly quoted) and the rest. */
function leadingIdentifier(segment: string): { token: string; quoted: boolean; rest: string } | null {
  const text = segment.trimStart();
  if (!text) return null;
  const skipped = skipQuotedOrComment(text, 0);
  if (skipped !== -1) return { token: text.slice(0, skipped), quoted: true, rest: text.slice(skipped) };
  const match = /^[^\s(),]+/.exec(text);
  if (!match) return null;
  return { token: match[0], quoted: false, rest: text.slice(match[0].length) };
}

const TABLE_CONSTRAINT_WORDS = new Set(["CONSTRAINT", "PRIMARY", "UNIQUE", "CHECK", "FOREIGN"]);
const COLUMN_CONSTRAINT_START =
  /\b(?:CONSTRAINT|PRIMARY|NOT|NULL|UNIQUE|CHECK|DEFAULT|COLLATE|REFERENCES|GENERATED|AS)\b/i;

/**
 * Derives the stored columns from a CREATE TABLE text.
 * `null` if the text cannot be parsed (the caller then shows „Column n“).
 */
export function parseCreateTable(sql: string): { columns: SqliteColumn[]; withoutRowid: boolean } | null {
  const body = splitCreateBody(sql);
  if (!body) return null;
  const withoutRowid = /\bWITHOUT\s+ROWID\b/i.test(body.tail);
  const columns: SqliteColumn[] = [];
  let primaryKeyColumn: string | null = null;
  for (const segment of body.segments) {
    const lead = leadingIdentifier(segment);
    if (!lead) continue;
    if (!lead.quoted && TABLE_CONSTRAINT_WORDS.has(lead.token.toUpperCase())) {
      const primary = /PRIMARY\s+KEY\s*\(([^,()]+)\)/i.exec(segment);
      if (primary) {
        const inner = leadingIdentifier(primary[1]!);
        if (inner) primaryKeyColumn = unquoteIdentifier(inner.token);
      }
      continue;
    }
    const rest = lead.rest;
    // Virtual generated columns are not stored in the record.
    if (/\bAS\s*\(/i.test(rest) && !/\bSTORED\b/i.test(rest)) continue;
    const constraintAt = COLUMN_CONSTRAINT_START.exec(rest);
    const declaredType = (constraintAt ? rest.slice(0, constraintAt.index) : rest).trim().replace(/\s+/g, " ");
    const upperType = declaredType.toUpperCase();
    const rowidAlias = !withoutRowid && upperType === "INTEGER" && /\bPRIMARY\s+KEY\b(?!\s+DESC\b)/i.test(rest);
    const realAffinity =
      !/INT/.test(upperType) &&
      !/CHAR|CLOB|TEXT/.test(upperType) &&
      !/BLOB/.test(upperType) &&
      /REAL|FLOA|DOUB/.test(upperType);
    columns.push({ name: unquoteIdentifier(lead.token), declaredType, rowidAlias, realAffinity });
  }
  if (columns.length === 0) return null;
  if (primaryKeyColumn !== null && !withoutRowid) {
    const wanted = primaryKeyColumn.toLowerCase();
    const column = columns.find((entry) => entry.name.toLowerCase() === wanted);
    if (column && column.declaredType.toUpperCase() === "INTEGER") column.rowidAlias = true;
  }
  return { columns, withoutRowid };
}

// ---------------------------------------------------------------------------
// Pages
// ---------------------------------------------------------------------------

class PageSource {
  private readonly cache = new Map<number, Uint8Array>();
  private readonly maxCached: number;
  private readonly bundle: number;

  constructor(
    private readonly read: ReadRange,
    readonly pageSize: number,
    private readonly pageLimit: () => number | null
  ) {
    this.maxCached = Math.max(16, Math.min(CACHE_MAX_PAGES, Math.floor(CACHE_BYTES / pageSize)));
    this.bundle = Math.max(1, Math.floor(BUNDLE_BYTES / pageSize));
  }

  /** Take over bytes already read from the start of the file as whole pages. */
  seed(bytes: Uint8Array): void {
    for (let index = 0; (index + 1) * this.pageSize <= bytes.length; index += 1) {
      this.store(index + 1, bytes.subarray(index * this.pageSize, (index + 1) * this.pageSize));
    }
  }

  private store(pageNumber: number, page: Uint8Array): void {
    this.cache.delete(pageNumber);
    this.cache.set(pageNumber, page);
    while (this.cache.size > this.maxCached) {
      const oldest = this.cache.keys().next();
      if (oldest.done) break;
      this.cache.delete(oldest.value);
    }
  }

  async get(pageNumber: number, budget: Budget, signal?: AbortSignal): Promise<Uint8Array> {
    const limit = this.pageLimit();
    if (!Number.isInteger(pageNumber) || pageNumber < 1 || (limit !== null && pageNumber > limit)) {
      throw new SqliteFormatError(
        "damaged",
        limit !== null ? "Damaged database: page pointer {page} lies outside the file ({pages} pages)." : "Damaged database: page pointer {page} lies outside the file.",
        { page: pageNumber, pages: limit ?? 0 }
      );
    }
    const cached = this.cache.get(pageNumber);
    if (cached) {
      // LRU: most recently used page goes to the end.
      this.cache.delete(pageNumber);
      this.cache.set(pageNumber, cached);
      return cached;
    }
    if (budget.remaining <= 0) {
      throw new SqliteFormatError("limit", "Read limit reached: too many pages in one step.");
    }
    budget.remaining -= 1;
    signal?.throwIfAborted();
    let count = this.bundle;
    if (limit !== null) count = Math.max(1, Math.min(count, limit - pageNumber + 1));
    const bytes = await this.read((pageNumber - 1) * this.pageSize, count * this.pageSize, signal);
    if (bytes.length < this.pageSize) {
      throw new SqliteFormatError(
        "truncated",
        "File truncated: page {page} lies wholly or partly beyond the end of the file.",
        { page: pageNumber }
      );
    }
    const usable = Math.min(count, Math.floor(bytes.length / this.pageSize));
    // Store in reverse so that the requested page ends up last (= newest) in the cache.
    for (let index = usable - 1; index >= 0; index -= 1) {
      this.store(pageNumber + index, bytes.subarray(index * this.pageSize, (index + 1) * this.pageSize));
    }
    return this.cache.get(pageNumber)!;
  }
}

interface PageHeader {
  type: number;
  cellCount: number;
  /** Start of the cell pointer array. */
  pointerStart: number;
  rightPointer: number;
}

function parsePageHeader(page: Uint8Array, pageNumber: number, usableSize: number): PageHeader {
  const base = pageNumber === 1 ? 100 : 0;
  const type = page[base]!;
  const interior = type === PAGE_TABLE_INTERIOR || type === PAGE_INDEX_INTERIOR;
  const cellCount = u16(page, base + 3);
  const pointerStart = base + (interior ? 12 : 8);
  if (pointerStart + cellCount * 2 > usableSize) {
    throw new SqliteFormatError(
      "damaged",
      "Damaged page {page}: cell count {cells} does not fit in the page.",
      { page: pageNumber, cells: cellCount }
    );
  }
  return { type, cellCount, pointerStart, rightPointer: interior ? u32(page, base + 8) : 0 };
}

function cellOffset(page: Uint8Array, header: PageHeader, index: number, pageNumber: number, usableSize: number): number {
  const offset = u16(page, header.pointerStart + index * 2);
  if (offset < header.pointerStart + header.cellCount * 2 || offset >= usableSize) {
    throw new SqliteFormatError(
      "damaged",
      "Damaged page {page}: cell pointer {cell} points outside the page.",
      { page: pageNumber, cell: index + 1 }
    );
  }
  return offset;
}

// ---------------------------------------------------------------------------
// Database
// ---------------------------------------------------------------------------

const SCHEMA_COLUMNS: SqliteColumn[] = ["type", "name", "tbl_name", "rootpage", "sql"].map((name) => ({
  name,
  declaredType: name === "rootpage" ? "INTEGER" : "TEXT",
  rowidAlias: false,
  realAffinity: false
}));

function parseHeader(bytes: Uint8Array, fileSize: number | null): SqliteHeader {
  if (bytes.length === 0) throw new SqliteFormatError("empty", "The file is empty.");
  let magicOk = bytes.length >= 16;
  for (let index = 0; magicOk && index < 16; index += 1) {
    if (bytes[index] !== MAGIC.charCodeAt(index)) magicOk = false;
  }
  if (!magicOk) {
    throw new SqliteFormatError("not-sqlite", "Not an SQLite database (header „SQLite format 3“ missing).");
  }
  if (bytes.length < 100) {
    throw new SqliteFormatError("truncated", "File truncated: the 100-byte header is incomplete.");
  }
  const rawPageSize = u16(bytes, 16);
  const pageSize = rawPageSize === 1 ? 65536 : rawPageSize;
  if (pageSize < 512 || pageSize > 65536 || (pageSize & (pageSize - 1)) !== 0) {
    throw new SqliteFormatError("damaged", "Damaged header: invalid page size {size}.", { size: rawPageSize });
  }
  const reservedBytes = bytes[20]!;
  const usableSize = pageSize - reservedBytes;
  if (usableSize < 480) {
    throw new SqliteFormatError("damaged", "Damaged header: {n} reserved bytes per page is too many.", { n: reservedBytes });
  }
  const writeVersion = bytes[18]!;
  const readVersion = bytes[19]!;
  const encodingCode = u32(bytes, 56);
  if (encodingCode > 3) {
    throw new SqliteFormatError("damaged", "Damaged header: unknown text encoding {code}.", { code: encodingCode });
  }
  const textEncoding: SqliteTextEncoding = encodingCode === 2 ? "UTF-16LE" : encodingCode === 3 ? "UTF-16BE" : "UTF-8";
  const changeCounter = u32(bytes, 24);
  const inHeaderPages = u32(bytes, 28);
  const versionValidFor = u32(bytes, 92);
  const declaredPageCount = inHeaderPages > 0 && versionValidFor === changeCounter ? inHeaderPages : null;
  const versionNumber = u32(bytes, 96);
  const warnings: string[] = [];
  const walMode = writeVersion === 2 || readVersion === 2;
  if (walMode) warnings.push(SQLITE_WAL_HINT);
  if (readVersion > 2) warnings.push(`Unknown format version ${readVersion}: contents may not be read correctly.`);
  if (fileSize !== null && declaredPageCount !== null && declaredPageCount * pageSize > fileSize) {
    warnings.push(
      `The file is shorter than stated in the header (${declaredPageCount} pages expected, ${Math.floor(
        fileSize / pageSize
      )} present in full) — possibly truncated.`
    );
  }
  return {
    pageSize,
    reservedBytes,
    usableSize,
    writeVersion,
    readVersion,
    walMode,
    textEncoding,
    declaredPageCount,
    pageCount: fileSize !== null ? Math.ceil(fileSize / pageSize) : declaredPageCount,
    fileSize,
    changeCounter,
    freelistPages: u32(bytes, 36),
    schemaCookie: u32(bytes, 40),
    schemaFormat: u32(bytes, 44),
    userVersion: i32(bytes, 60),
    applicationId: i32(bytes, 68),
    sqliteVersion:
      versionNumber > 0
        ? `${Math.floor(versionNumber / 1_000_000)}.${Math.floor(versionNumber / 1000) % 1000}.${versionNumber % 1000}`
        : null,
    warnings
  };
}

interface ScanResult {
  rows: SqliteRow[];
  done: boolean;
  after: bigint | null;
  truncatedCells: number;
}

/** Errors that affect only the single record (the row is shown as damaged). */
function isRowLevelError(error: unknown): error is SqliteFormatError {
  return error instanceof SqliteFormatError && (error.code === "damaged" || error.code === "truncated");
}

class Database implements SqliteDatabase {
  objects: SqliteObject[] = [];
  private readonly decoder: TextDecoder;
  private readonly maxCellBytes: number;
  private readonly maxRowBytes: number;
  private readonly maxRequests: number;

  constructor(
    readonly header: SqliteHeader,
    private readonly pages: PageSource,
    options: SqliteOpenOptions
  ) {
    this.decoder = new TextDecoder(this.encodingLabel(), { ignoreBOM: true });
    this.maxRowBytes = Math.max(1024, options.maxRowBytes ?? DEFAULT_MAX_ROW_BYTES);
    this.maxCellBytes = Math.max(16, Math.min(options.maxCellBytes ?? DEFAULT_MAX_CELL_BYTES, this.maxRowBytes));
    this.maxRequests = Math.max(8, options.maxRequestsPerCall ?? DEFAULT_MAX_REQUESTS);
  }

  private encodingLabel(): string {
    return this.header.textEncoding === "UTF-8" ? "utf-8" : this.header.textEncoding === "UTF-16LE" ? "utf-16le" : "utf-16be";
  }

  private decodeText(bytes: Uint8Array, complete: boolean): string {
    if (complete) return this.decoder.decode(bytes);
    // Truncated text: a cut-off character at the end is held back instead of shown as a replacement character.
    return new TextDecoder(this.encodingLabel(), { ignoreBOM: true }).decode(bytes, { stream: true });
  }

  // -- Schema ---------------------------------------------------------------

  async loadSchema(signal?: AbortSignal): Promise<void> {
    const objects: SqliteObject[] = [
      {
        type: "table",
        name: "sqlite_schema",
        tableName: "sqlite_schema",
        rootPage: 1,
        sql: "CREATE TABLE sqlite_schema(type text, name text, tbl_name text, rootpage integer, sql text)",
        system: true,
        columns: SCHEMA_COLUMNS,
        withoutRowid: false,
        virtual: false,
        readable: true,
        unreadableReason: null
      }
    ];
    let after: bigint | null = null;
    let unreadable = 0;
    for (;;) {
      // The catalog is small but a prerequisite for everything else: more generous budget.
      const budget: Budget = { remaining: this.maxRequests * 2 };
      const result: ScanResult = await this.scan(1, after, 1000, SCHEMA_COLUMNS, budget, signal);
      for (const row of result.rows) {
        const object = this.schemaObject(row);
        if (object) objects.push(object);
        else unreadable += 1;
      }
      after = result.after;
      if (result.done) break;
      if (objects.length >= MAX_SCHEMA_OBJECTS) {
        this.header.warnings.push(`Catalog truncated: only the first ${MAX_SCHEMA_OBJECTS} objects are shown.`);
        break;
      }
    }
    if (unreadable > 0) {
      this.header.warnings.push(
        unreadable === 1
          ? "1 catalog entry is damaged and was skipped."
          : `${unreadable} catalog entries are damaged and were skipped.`
      );
    }
    this.objects = objects;
  }

  private schemaObject(row: SqliteRow): SqliteObject | null {
    if (row.error) return null;
    const [type, name, tableName, rootPage, sql] = row.values;
    if (type?.kind !== "text" || name?.kind !== "text") return null;
    if (type.text !== "table" && type.text !== "index" && type.text !== "view" && type.text !== "trigger") return null;
    const sqlText = sql?.kind === "text" ? sql.text : null;
    const root = rootPage?.kind === "integer" ? Number(rootPage.text) : 0;
    const object: SqliteObject = {
      type: type.text,
      name: name.text,
      tableName: tableName?.kind === "text" ? tableName.text : name.text,
      rootPage: Number.isSafeInteger(root) ? root : 0,
      sql: sqlText,
      system: name.text.toLowerCase().startsWith("sqlite_"),
      columns: [],
      withoutRowid: false,
      virtual: false,
      readable: false,
      unreadableReason: null
    };
    if (object.type !== "table") {
      object.unreadableReason =
        object.type === "view"
          ? "Views are stored queries and contain no rows of their own."
          : object.type === "index"
            ? "Indexes are not displayed as rows."
            : "Triggers contain no rows.";
      return object;
    }
    object.virtual = sqlText !== null && /^\s*CREATE\s+VIRTUAL\s+TABLE\b/i.test(sqlText);
    const parsed = sqlText !== null && !object.virtual ? parseCreateTable(sqlText) : null;
    if (parsed) {
      object.columns = parsed.columns;
      object.withoutRowid = parsed.withoutRowid;
    } else if (sqlText !== null && /\bWITHOUT\s+ROWID[\s;]*$/i.test(sqlText)) {
      // `[\s;]*` instead of `\s*;?\s*`: that pattern searches quadratically on long whitespace.
      object.withoutRowid = true;
    }
    if (object.virtual || object.withoutRowid || object.rootPage < 1) {
      object.unreadableReason = SQLITE_UNREADABLE_HINT;
    } else {
      object.readable = true;
    }
    return object;
  }

  // -- Rows ------------------------------------------------------------------

  async readRows(table: SqliteObject | string, options: SqliteReadRowsOptions = {}): Promise<SqliteRowsPage> {
    const object = typeof table === "string" ? this.objects.find((entry) => entry.type === "table" && entry.name === table) : table;
    if (!object) throw new SqliteFormatError("not-displayable", "Table „{name}“ is not in the catalog.", { name: String(table) });
    if (!object.readable) {
      throw new SqliteFormatError("not-displayable", "„{name}“: {reason}", { name: object.name, reason: object.unreadableReason ?? SQLITE_UNREADABLE_HINT });
    }
    const limit = Math.max(1, Math.min(1000, Math.floor(options.limit ?? 100)));
    const start = options.cursor ?? options.afterRowId ?? null;
    let after: bigint | null = null;
    if (start !== null) {
      try {
        after = BigInt(start);
      } catch {
        throw new SqliteFormatError("damaged", "Invalid continuation cursor.");
      }
    }
    const budget: Budget = { remaining: this.maxRequests };
    const result = await this.scan(object.rootPage, after, limit, object.columns, budget, options.signal);
    const names = object.columns.map((column) => column.name);
    let width = names.length;
    for (const row of result.rows) width = Math.max(width, row.values.length);
    for (let index = names.length; index < width; index += 1) names.push(`Column ${index + 1}`);
    for (const row of result.rows) {
      if (row.error) continue;
      while (row.values.length < width) row.values.push({ kind: "missing" });
    }
    return {
      columns: names,
      rows: result.rows,
      done: result.done,
      nextCursor: result.done || result.after === null ? null : result.after.toString(),
      truncatedCells: result.truncatedCells
    };
  }

  /**
   * Finds the leaf with the first rowid > `after`. `upper` is the smallest
   * separator key on the way: all rows of the leaf are ≤ `upper`; without
   * `upper` it is the last leaf.
   */
  private async seekLeaf(
    rootPage: number,
    after: bigint | null,
    budget: Budget,
    signal?: AbortSignal
  ): Promise<{ page: Uint8Array; pageNumber: number; header: PageHeader; upper: bigint | null }> {
    const usable = this.header.usableSize;
    const visited = new Set<number>();
    let pageNumber = rootPage;
    let upper: bigint | null = null;
    for (let depth = 0; depth < MAX_TREE_DEPTH; depth += 1) {
      if (visited.has(pageNumber)) {
        throw new SqliteFormatError("damaged", "Damaged table tree: cycle via page {page}.", { page: pageNumber });
      }
      visited.add(pageNumber);
      const page = await this.pages.get(pageNumber, budget, signal);
      const header = parsePageHeader(page, pageNumber, usable);
      if (header.type === PAGE_TABLE_LEAF) return { page, pageNumber, header, upper };
      if (header.type !== PAGE_TABLE_INTERIOR) {
        throw new SqliteFormatError(
          "damaged",
          header.type === PAGE_INDEX_INTERIOR || header.type === PAGE_INDEX_LEAF
            ? "Page {page} is an index page, a table page was expected (WITHOUT ROWID table or damaged pointer)."
            : "Damaged table tree: page {page} has the unknown type 0x{type}.",
          { page: pageNumber, type: header.type.toString(16).padStart(2, "0") }
        );
      }
      let next = header.rightPointer;
      for (let index = 0; index < header.cellCount; index += 1) {
        const offset = cellOffset(page, header, index, pageNumber, usable);
        if (offset + 4 >= usable) {
          throw new SqliteFormatError("damaged", "Damaged page {page}: cell {cell} extends past the page.", { page: pageNumber, cell: index + 1 });
        }
        const [key] = readVarint(page, offset + 4, usable);
        if (after === null || key > after) {
          next = u32(page, offset);
          if (upper === null || key < upper) upper = key;
          break;
        }
      }
      pageNumber = next;
    }
    throw new SqliteFormatError("limit", "Table tree deeper than {n} levels — probably damaged.", { n: MAX_TREE_DEPTH });
  }

  private async scan(
    rootPage: number,
    start: bigint | null,
    limit: number,
    columns: SqliteColumn[],
    budget: Budget,
    signal?: AbortSignal
  ): Promise<ScanResult> {
    const usable = this.header.usableSize;
    const rows: SqliteRow[] = [];
    const counter = { truncated: 0 };
    let values = 0;
    let after = start;
    try {
      for (let leaves = 0; leaves < MAX_LEAVES_PER_CALL; leaves += 1) {
        signal?.throwIfAborted();
        const leaf = await this.seekLeaf(rootPage, after, budget, signal);
        for (let index = 0; index < leaf.header.cellCount; index += 1) {
          const offset = cellOffset(leaf.page, leaf.header, index, leaf.pageNumber, usable);
          const [payloadSize, afterSize] = readVarint(leaf.page, offset, usable);
          const [rowid, payloadStart] = readVarint(leaf.page, afterSize, usable);
          if (after !== null && rowid <= after) continue;
          if (rows.length >= limit) return { rows, done: false, after, truncatedCells: counter.truncated };
          let row: SqliteRow;
          try {
            row = {
              rowid: rowid.toString(),
              values: await this.readRecord(leaf.page, leaf.pageNumber, payloadStart, payloadSize, rowid, columns, counter, budget, signal)
            };
          } catch (error) {
            if (!isRowLevelError(error)) throw error;
            row = { rowid: rowid.toString(), values: [], error: error.message, failure: error };
          }
          rows.push(row);
          after = rowid;
          values += row.values.length;
          if (values >= MAX_VALUES_PER_CALL) return { rows, done: false, after, truncatedCells: counter.truncated };
        }
        if (leaf.upper === null) return { rows, done: true, after, truncatedCells: counter.truncated };
        // Strictly increasing (upper > previous after) — even a crafted tree cannot loop here.
        if (after === null || leaf.upper > after) after = leaf.upper;
      }
    } catch (error) {
      // Read limit hit mid-step: return what has been read so far, the caller continues.
      if (error instanceof SqliteFormatError && error.code === "limit" && rows.length > 0) {
        return { rows, done: false, after, truncatedCells: counter.truncated };
      }
      throw error;
    }
    if (rows.length > 0) return { rows, done: false, after, truncatedCells: counter.truncated };
    throw new SqliteFormatError("limit", "Read limit reached: too many leaf pages without rows.");
  }

  /** Reads a record at `payloadStart` on the leaf page, following overflow pages if needed. */
  private async readRecord(
    page: Uint8Array,
    pageNumber: number,
    payloadStart: number,
    payloadSizeRaw: bigint,
    rowid: bigint,
    columns: SqliteColumn[],
    counter: { truncated: number },
    budget: Budget,
    signal?: AbortSignal
  ): Promise<SqliteValue[]> {
    const usable = this.header.usableSize;
    if (payloadSizeRaw < 0n || payloadSizeRaw > 0x7fffffffn) {
      throw new SqliteFormatError("damaged", "Damaged record: impossible payload size {size}.", { size: String(payloadSizeRaw) });
    }
    const total = Number(payloadSizeRaw);
    // Local part of the payload (file format, section „B-tree Cell Format“).
    const maxLocal = usable - 35;
    let local = total;
    if (total > maxLocal) {
      const minLocal = Math.floor(((usable - 12) * 32) / 255) - 23;
      const candidate = minLocal + ((total - minLocal) % (usable - 4));
      local = candidate <= maxLocal ? candidate : minLocal;
    }
    const hasOverflow = local < total;
    if (payloadStart + local + (hasOverflow ? 4 : 0) > usable) {
      throw new SqliteFormatError("damaged", "Damaged page {page}: record extends past the page.", { page: pageNumber });
    }
    let data = page.subarray(payloadStart, payloadStart + local);
    let nextOverflow = hasOverflow ? u32(page, payloadStart + local) : 0;
    const visited = new Set<number>([pageNumber]);
    const ensure = async (wanted: number): Promise<void> => {
      const target = Math.min(wanted, total);
      if (data.length >= target) return;
      const chunks: Uint8Array[] = [data];
      let have = data.length;
      while (have < target) {
        if (nextOverflow === 0) {
          throw new SqliteFormatError("damaged", "Damaged record: overflow chain ends prematurely.");
        }
        if (visited.has(nextOverflow)) {
          throw new SqliteFormatError("damaged", "Damaged record: cycle in the overflow chain (page {page}).", { page: nextOverflow });
        }
        visited.add(nextOverflow);
        const overflow = await this.pages.get(nextOverflow, budget, signal);
        const take = Math.min(usable - 4, total - have);
        chunks.push(overflow.subarray(4, 4 + take));
        have += take;
        nextOverflow = u32(overflow, 0);
      }
      const merged = new Uint8Array(have);
      let position = 0;
      for (const chunk of chunks) {
        merged.set(chunk, position);
        position += chunk.length;
      }
      data = merged;
    };

    if (total === 0) return [];
    const [headerSizeRaw, typesStart] = readVarint(data, 0, data.length);
    if (headerSizeRaw < BigInt(typesStart) || headerSizeRaw > BigInt(total)) {
      throw new SqliteFormatError("damaged", "Damaged record: header length does not match the payload.");
    }
    const headerSize = Number(headerSizeRaw);
    if (headerSize > this.maxRowBytes) {
      throw new SqliteFormatError("damaged", "Damaged record: header exceeds the per-row read limit.");
    }
    await ensure(headerSize);
    const serialTypes: number[] = [];
    let position = typesStart;
    while (position < headerSize) {
      const [serial, next] = readVarint(data, position, headerSize);
      if (serial < 0n || serial > 0xffffffffn) {
        throw new SqliteFormatError("damaged", "Damaged record: invalid serial type.");
      }
      serialTypes.push(Number(serial));
      if (serialTypes.length > MAX_COLUMNS) {
        throw new SqliteFormatError("damaged", "Damaged record: more than {n} values.", { n: MAX_COLUMNS });
      }
      position = next;
    }

    // Determine the layout first, then read only as far as needed (limits per cell and per row).
    const lengths = serialTypes.map(serialLength);
    let offset = headerSize;
    let needed = headerSize;
    for (let index = 0; index < serialTypes.length; index += 1) {
      const length = lengths[index]!;
      if (length < 0) throw new SqliteFormatError("damaged", "Damaged record: reserved serial type {type}.", { type: serialTypes[index]! });
      if (offset + length > total) {
        throw new SqliteFormatError("damaged", "Damaged record: values extend past the payload.");
      }
      const serial = serialTypes[index]!;
      const wanted = serial >= 12 ? Math.min(length, serial % 2 === 0 ? BLOB_PREVIEW_BYTES : this.maxCellBytes) : length;
      if (wanted > 0 && offset + wanted <= this.maxRowBytes) needed = Math.max(needed, offset + wanted);
      else if (wanted > 0 && offset < this.maxRowBytes && serial >= 12) needed = this.maxRowBytes;
      offset += length;
    }
    await ensure(needed);

    const values: SqliteValue[] = [];
    offset = headerSize;
    for (let index = 0; index < serialTypes.length; index += 1) {
      const serial = serialTypes[index]!;
      const length = lengths[index]!;
      const column = columns[index];
      const available = Math.max(0, Math.min(length, data.length - offset));
      if (serial === 0) {
        values.push(column?.rowidAlias ? { kind: "integer", text: rowid.toString() } : { kind: "null" });
      } else if (serial === 8 || serial === 9) {
        values.push(numeric(serial === 8 ? 0n : 1n, column));
      } else if (serial <= 6) {
        if (available < length) {
          values.push({ kind: "unavailable" });
          counter.truncated += 1;
        } else {
          values.push(numeric(readSignedInteger(data, offset, length), column));
        }
      } else if (serial === 7) {
        if (available < length) {
          values.push({ kind: "unavailable" });
          counter.truncated += 1;
        } else {
          values.push({ kind: "real", value: new DataView(data.buffer, data.byteOffset + offset, 8).getFloat64(0) });
        }
      } else if (available === 0 && length > 0) {
        // TEXT/BLOB starts beyond the per-row read limit (e.g. after a very large BLOB).
        values.push({ kind: "unavailable" });
        counter.truncated += 1;
      } else if (serial % 2 === 0) {
        const shown = Math.min(available, BLOB_PREVIEW_BYTES);
        values.push({ kind: "blob", hex: toHex(data.subarray(offset, offset + shown)), byteLength: length, shownBytes: shown });
      } else {
        const shown = Math.min(available, this.maxCellBytes);
        const complete = shown === length;
        if (!complete) counter.truncated += 1;
        values.push({
          kind: "text",
          text: this.decodeText(data.subarray(offset, offset + shown), complete),
          byteLength: length,
          truncatedBytes: length - shown
        });
      }
      offset += length;
    }
    return values;
  }
}

/** Length of the value for a serial type; -1 = reserved (10, 11). */
function serialLength(serial: number): number {
  if (serial >= 12) return Math.floor((serial - 12) / 2);
  switch (serial) {
    case 0:
    case 8:
    case 9:
      return 0;
    case 1:
      return 1;
    case 2:
      return 2;
    case 3:
      return 3;
    case 4:
      return 4;
    case 5:
      return 6;
    case 6:
    case 7:
      return 8;
    default:
      return -1;
  }
}

function readSignedInteger(data: Uint8Array, offset: number, length: number): bigint {
  if (length === 8) return new DataView(data.buffer, data.byteOffset + offset, 8).getBigInt64(0);
  let value = 0;
  for (let index = 0; index < length; index += 1) value = value * 256 + data[offset + index]!;
  if (data[offset]! >= 0x80) value -= 2 ** (8 * length);
  return BigInt(value);
}

function numeric(value: bigint, column: SqliteColumn | undefined): SqliteValue {
  // SQLite stores integer values of a REAL column compactly as integers.
  if (column?.realAffinity) return { kind: "real", value: Number(value) };
  return { kind: "integer", text: value.toString() };
}

/**
 * Opens an SQLite database via the read function: checks the header and
 * reads the catalog. Throws `SqliteFormatError` (code `empty`, `not-sqlite`,
 * `truncated`, `damaged`, `limit`).
 */
export async function openSqlite(read: ReadRange, options: SqliteOpenOptions = {}): Promise<SqliteDatabase> {
  const first = await read(0, FIRST_READ_BYTES, options.signal);
  const sizeOption = options.fileSize;
  const fileSizeRaw = typeof sizeOption === "function" ? sizeOption() : (sizeOption ?? null);
  const fileSize = fileSizeRaw !== null && Number.isFinite(fileSizeRaw) && fileSizeRaw >= 0 ? fileSizeRaw : null;
  const header = parseHeader(first, fileSize);
  const pages = new PageSource(read, header.pageSize, () => header.pageCount);
  pages.seed(first);
  const database = new Database(header, pages, options);
  await database.loadSchema(options.signal);
  return database;
}

/** Display form of a value as plain text (for table cells and tests). */
export function formatSqliteValue(value: SqliteValue): string {
  switch (value.kind) {
    case "null":
      return "NULL";
    case "integer":
      return value.text;
    case "real":
      return Number.isInteger(value.value) && Math.abs(value.value) < 1e15 ? value.value.toFixed(1) : String(value.value);
    case "text":
      return value.truncatedBytes > 0 ? `${value.text}… (${value.truncatedBytes} bytes truncated)` : value.text;
    case "blob":
      return value.byteLength === 0
        ? "x'' (0 bytes)"
        : `x'${value.hex}${value.shownBytes < value.byteLength ? "…" : ""}' (${value.byteLength} bytes)`;
    case "missing":
      return "(default value)";
    case "unavailable":
      return "(not read)";
  }
}
