// Whether a file is shown in the SQLite viewer: a tiny module, so callers can decide that without
// loading the viewer itself (it loads on demand, see ../lazy.tsx).

const SQLITE_EXTENSIONS = new Set(["sqlite", "sqlite3", "sqlitedb", "db", "db3"]);

/**
 * `true` for files whose name/extension suggests an SQLite database
 * (`sqlite`, `sqlite3`, `sqlitedb`, `db`, `db3`). Companion files (`-wal`,
 * `-shm`, `-journal`) do not count.
 */
export function looksLikeSqliteFile(name: string | null | undefined, extension?: string | null): boolean {
  const lowerName = (name ?? "").trim().toLowerCase();
  if (/-(wal|shm|journal)$/.test(lowerName)) return false;
  let ext = (extension ?? "").trim().toLowerCase().replace(/^\./, "");
  if (!ext) {
    const dot = lowerName.lastIndexOf(".");
    ext = dot >= 0 ? lowerName.slice(dot + 1) : "";
  }
  return SQLITE_EXTENSIONS.has(ext);
}
