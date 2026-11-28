// Check of the SQLite reader in the file viewer (`sqlite-reader.ts`) against databases created by
// sql.js: paged reading, 64-bit values, text encodings, page sizes, overflow pages, wide
// rows – and damaged variants, which may only produce `SqliteFormatError`.
// Usage: npm run sqlite
import initSqlJs, { type Database } from "sql.js";
import { openSqlite, SqliteFormatError, type SqliteRow } from "../src/components/viewers/sqlite/sqlite-reader.ts";

let failed = 0;
const ok = (cond: boolean, m: string) => {
  if (!cond) {
    failed += 1;
    console.error("FAIL", m);
  }
};

const SQL = await initSqlJs();
const make = (fill: (db: Database) => void): Uint8Array => {
  const db = new SQL.Database();
  fill(db);
  const bytes = db.export();
  db.close();
  return bytes;
};
const open = (bytes: Uint8Array, maxRequestsPerCall?: number) => openSqlite(async (offset, length) => bytes.subarray(offset, offset + length), { fileSize: bytes.length, maxRequestsPerCall });
const readAll = async (bytes: Uint8Array, table: string, limit = 1000) => {
  const db = await open(bytes);
  const rows: SqliteRow[] = [];
  let cursor: string | null = null;
  for (;;) {
    const page = await db.readRows(table, { limit, cursor });
    rows.push(...page.rows);
    if (page.done) return { db, rows };
    cursor = page.nextCursor;
  }
};

// Multi-level tree, all storage classes, 64-bit values without rounding.
{
  const bytes = make((db) => {
    db.run("CREATE TABLE t(id INTEGER PRIMARY KEY, a TEXT, b REAL, c BLOB, d INT)");
    db.run("BEGIN");
    for (let i = 1; i <= 2500; i++) db.run("INSERT INTO t VALUES (?,?,?,?,?)", [i, `zeile ${i}${"ä".repeat(i % 50)}`, i, new Uint8Array(i % 300), i * 1e10]);
    db.run("INSERT INTO t VALUES (9007199254740993, 'gross', 1.5, x'', -9223372036854775807)");
    db.run("COMMIT");
  });
  const { rows } = await readAll(bytes, "t");
  const last = rows.at(-1)!;
  ok(rows.length === 2501, `Zeilenzahl ${rows.length}`);
  ok(last.rowid === "9007199254740993" && JSON.stringify(last.values[0]) === '{"kind":"integer","text":"9007199254740993"}', "rowid-Alias 64 Bit");
  ok(JSON.stringify(last.values[4]) === '{"kind":"integer","text":"-9223372036854775807"}', "INT 64 Bit");
  ok(JSON.stringify(rows[1]!.values[2]) === '{"kind":"real","value":2}', "REAL affinity");
  ok(rows[299]!.values[3]!.kind === "blob" && (rows[299]!.values[3] as { byteLength: number }).byteLength === 0, "empty BLOB");
}

// Text encodings, page sizes (also 65536) and truncated text from overflow pages.
for (const [encoding, pageSize] of [["UTF-16le", 65536], ["UTF-16be", 512], ["UTF-8", 1024]] as const) {
  const bytes = make((db) => {
    db.run(`PRAGMA page_size=${pageSize}`);
    db.run(`PRAGMA encoding='${encoding}'`);
    db.run("CREATE TABLE t(a TEXT)");
    db.run("INSERT INTO t VALUES ('grüezi 😀')");
    db.run("INSERT INTO t VALUES (?)", ["x".repeat(200_000)]);
  });
  const { db, rows } = await readAll(bytes, "t");
  const long = rows[1]!.values[0] as { kind: string; truncatedBytes: number };
  ok(db.header.pageSize === pageSize && JSON.stringify(rows[0]!.values[0]).includes("grüezi 😀") && long.kind === "text" && long.truncatedBytes > 0, `${encoding}, page ${pageSize}`);
}

// Very wide rows: a call ends at the value budget, the continuation returns the rest.
{
  const cols = 1900;
  const bytes = make((db) => {
    db.run(`CREATE TABLE w(${Array.from({ length: cols }, (_, i) => `c${i}`).join(",")})`);
    db.run("BEGIN");
    for (let i = 0; i < 300; i++) db.run(`INSERT INTO w(c0) VALUES (${i})`);
    db.run("COMMIT");
  });
  const db = await open(bytes);
  const first = await db.readRows("w", { limit: 1000 });
  ok(!first.done && first.rows.length < 300 && first.rows.length * cols < 200_000 + cols, `wide rows: ${first.rows.length} rows in the first step`);
  ok((await readAll(bytes, "w")).rows.length === 300, "wide rows: continuation complete");
}

// CREATE text without parentheses with long whitespace: the WITHOUT ROWID pattern must not search quadratically.
{
  const db = make((d) => {
    d.run("CREATE TABLE x(a)");
    d.run("PRAGMA writable_schema=1");
    d.run("UPDATE sqlite_master SET sql = ? WHERE name = 'x'", [`CREATE TABLE x WITHOUT ROWID${" ".repeat(60_000)}x`]);
  });
  const t0 = Date.now();
  const opened = await open(db);
  ok(Date.now() - t0 < 1000, `catalog with long whitespace in ${Date.now() - t0} ms`);
  ok(opened.objects.some((o) => o.name === "x"), "catalog entry read");
}

// Damaged variants: randomly overwritten bytes. Only `SqliteFormatError` is allowed.
{
  const base = make((db) => {
    db.run("CREATE TABLE t(id INTEGER PRIMARY KEY, a TEXT, b BLOB)");
    db.run("BEGIN");
    for (let i = 1; i <= 1500; i++) db.run("INSERT INTO t VALUES (?,?,?)", [i, "t".repeat(i % 900), new Uint8Array((i * 7) % 5000)]);
    db.run("COMMIT");
  });
  let seed = 12345;
  const rnd = () => (seed = (seed * 1103515245 + 12345) & 0x7fffffff) / 0x7fffffff;
  let foreign = 0;
  for (let k = 0; k < 150; k++) {
    const b = base.slice();
    // Half of the runs deliberately hit page headers and cell pointers (start of each page).
    for (let f = 0, n = 1 + Math.floor(rnd() * 20); f < n; f++) {
      const at = k % 2 ? 100 + Math.floor(rnd() * (b.length - 100)) : Math.floor(rnd() * (b.length / 4096)) * 4096 + Math.floor(rnd() * 40) + (rnd() < 0.2 ? 100 : 0);
      if (at >= 16 && at < b.length) b[at] = Math.floor(rnd() * 256);
    }
    try {
      const db = await open(b, 200);
      for (const o of db.objects.filter((x) => x.readable).slice(0, 3)) {
        let cursor: string | null = null;
        for (let i = 0; i < 6; i++) {
          const page = await db.readRows(o, { limit: 1000, cursor });
          if (page.done || !page.nextCursor) break;
          cursor = page.nextCursor;
        }
      }
    } catch (e) {
      if (!(e instanceof SqliteFormatError)) {
        foreign += 1;
        if (foreign < 4) console.error(e);
      }
    }
  }
  ok(foreign === 0, `damaged variants: ${foreign} foreign errors`);
}

console.log(failed ? `${failed} failed` : "ok");
process.exit(failed ? 1 : 0);
