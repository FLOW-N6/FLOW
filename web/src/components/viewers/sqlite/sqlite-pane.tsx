/**
 * SQLite view in the file viewer: table list and the first rows
 * of an SQLite file — read-only. The browser reads the file itself via
 * HTTP range (no server involvement), see `sqlite-reader.ts`.
 *
 * All values from the file are inserted exclusively as text nodes.
 */
import { formatCount } from "../../../format";
import { t } from "../../../i18n";
import { type KeyboardEvent, useCallback, useEffect, useMemo, useRef, useState } from "react";

import { HttpRangeError, createHttpRangeReader } from "./http-range";
export { looksLikeSqliteFile } from "./sqlite-detect";
import {
  SQLITE_UNREADABLE_HINT,
  SqliteFormatError,
  type SqliteDatabase,
  type SqliteObject,
  type SqliteRow,
  type SqliteValue,
  openSqlite
} from "./sqlite-reader";
import { sqliteColumnText, sqliteErrorText, sqliteReasonText, sqliteValueText, sqliteWarningText } from "./sqlite-messages";

const PAGE_ROWS = 100;
/** Rows kept in memory and in the table: "more rows" beyond that drops the oldest ones, so a huge
 *  table read page by page does not grow the page without limit. */
const MAX_KEPT_ROWS = 2000;
/** Longer values are truncated in the cell and can be expanded. */
const CELL_PREVIEW_CHARS = 120;
const NO_BYTES_TEXT = () => t("No bytes: the file is empty or not readable.");

type DatabaseState =
  | { url: string; status: "loading" }
  | { url: string; status: "error"; message: string }
  | { url: string; status: "ready"; db: SqliteDatabase };

interface RowsState {
  key: string;
  columns: string[];
  rows: SqliteRow[];
  cursor: string | null;
  done: boolean;
  loading: boolean;
  error: string | null;
  truncatedCells: number;
  /** Rows read earlier and no longer kept (beyond `MAX_KEPT_ROWS`). */
  dropped: number;
}

interface CellDetail {
  rowid: string;
  column: string;
  value: SqliteValue;
}

const KIND_LABEL: Record<SqliteObject["type"], () => string> = {
  table: () => t("Table"),
  view: () => t("View"),
  index: () => t("Index"),
  trigger: () => t("Trigger")
};
const KIND_ORDER: Record<SqliteObject["type"], number> = { table: 0, view: 1, index: 2, trigger: 3 };

function objectKey(object: SqliteObject): string {
  return `${object.type}:${object.name}`;
}

function isAbort(error: unknown, signal: AbortSignal): boolean {
  return signal.aborted || (error instanceof Error && error.name === "AbortError");
}

function describeError(error: unknown): string {
  if (error instanceof SqliteFormatError) return error.code === "empty" ? NO_BYTES_TEXT() : sqliteErrorText(error);
  if (error instanceof HttpRangeError) {
    if (error.status === 404) return NO_BYTES_TEXT();
    return t("Content not readable ({error}).", { error: error.message });
  }
  return t("Content not readable ({error}).", { error: error instanceof Error ? error.message : String(error) });
}


/** Order of the list: tables, views, indexes, triggers; system objects last in each group. */
function sortObjects(objects: SqliteObject[]): SqliteObject[] {
  return [...objects].sort(
    (left, right) =>
      KIND_ORDER[left.type] - KIND_ORDER[right.type] ||
      Number(left.system) - Number(right.system) ||
      left.name.localeCompare(right.name, "de")
  );
}

function ValueCell({ value, onExpand }: { value: SqliteValue; onExpand: () => void }) {
  if (value.kind === "null" || value.kind === "missing" || value.kind === "unavailable") {
    return <span className="sqlite-pane__muted">{sqliteValueText(value)}</span>;
  }
  if (value.kind === "integer" || value.kind === "real") {
    return <span className="sqlite-pane__number">{sqliteValueText(value)}</span>;
  }
  if (value.kind === "blob") {
    const clipped = value.hex.length > 32;
    const label = `x'${value.hex.slice(0, 32)}${clipped || value.shownBytes < value.byteLength ? "…" : ""}'`;
    const size = <span className="sqlite-pane__muted"> ({t("{n} bytes", { n: formatCount(value.byteLength) })})</span>;
    if (!clipped) {
      return (
        <span className="sqlite-pane__blob">
          {label}
          {size}
        </span>
      );
    }
    return (
      <button type="button" className="sqlite-pane__expand sqlite-pane__blob" onClick={onExpand} title={t("Show whole excerpt")}>
        {label}
        {size}
      </button>
    );
  }
  const long = value.text.length > CELL_PREVIEW_CHARS || value.truncatedBytes > 0 || value.text.includes("\n");
  if (!long) return <span>{value.text}</span>;
  const preview = value.text.slice(0, CELL_PREVIEW_CHARS);
  return (
    <button type="button" className="sqlite-pane__expand" onClick={onExpand} title={t("Show whole value")}>
      {preview}
      <span className="sqlite-pane__muted">
        {value.text.length > CELL_PREVIEW_CHARS || value.truncatedBytes > 0 ? "…" : ""}
        {value.truncatedBytes > 0 ? ` (${t("{n} bytes truncated", { n: formatCount(value.truncatedBytes) })})` : ""}
      </span>
    </button>
  );
}

/** Row a record was read from: its table (when known) is preselected and the row with this rowid marked. */
export type SqliteMark = { table: string | null; rowid: string };

/** Rows shown before the marked row, so it does not stand alone at the top. */
const MARK_CONTEXT_ROWS = 3n;

export function SqlitePane({ contentUrl, fileSize, mark }: { contentUrl: string; fileSize: number | null; mark?: SqliteMark | null }) {
  const [database, setDatabase] = useState<DatabaseState>({ url: contentUrl, status: "loading" });
  const [selectedKey, setSelectedKey] = useState<string | null>(null);
  const [rowsState, setRowsState] = useState<RowsState | null>(null);
  const [detail, setDetail] = useState<CellDetail | null>(null);
  const rowsAbort = useRef<AbortController | null>(null);
  const optionRefs = useRef(new Map<string, HTMLButtonElement>());

  // Open file: read header and catalog. If the file changes, the running fetch is aborted.
  useEffect(() => {
    const controller = new AbortController();
    setDatabase({ url: contentUrl, status: "loading" });
    setSelectedKey(null);
    setRowsState(null);
    setDetail(null);
    const reader = createHttpRangeReader(contentUrl);
    openSqlite(reader.read, { fileSize: () => reader.totalSize() ?? fileSize, signal: controller.signal })
      .then((db) => {
        if (controller.signal.aborted) return;
        // Preselection in list order: first readable table that is not a system table.
        const sorted = sortObjects(db.objects);
        const marked = mark?.table ? sorted.find((object) => object.type === "table" && object.name.toLowerCase() === mark.table!.toLowerCase()) : undefined;
        const first = marked ?? sorted.find((object) => object.readable && !object.system) ?? sorted.find((object) => !object.system) ?? sorted[0];
        setDatabase({ url: contentUrl, status: "ready", db });
        setSelectedKey(first ? objectKey(first) : null);
      })
      .catch((error: unknown) => {
        if (isAbort(error, controller.signal)) return;
        setDatabase({ url: contentUrl, status: "error", message: describeError(error) });
      });
    return () => controller.abort();
  }, [contentUrl, fileSize, mark?.table]);

  const db = database.status === "ready" && database.url === contentUrl ? database.db : null;
  const objects = useMemo(() => (db ? sortObjects(db.objects) : []), [db]);
  const selected = useMemo(() => objects.find((object) => objectKey(object) === selectedKey) ?? null, [objects, selectedKey]);

  /** The marked table is read from its start after all ("Show from the start"). */
  const [fromStart, setFromStart] = useState(false);
  useEffect(() => setFromStart(false), [contentUrl, mark?.table, mark?.rowid]);

  /** rowid after which the marked table is read, or null when the table is read from its start. */
  const markStart = (object: SqliteObject): bigint | null => {
    if (fromStart || !mark?.table || object.type !== "table" || object.name.toLowerCase() !== mark.table.toLowerCase() || !/^\d+$/.test(mark.rowid)) return null;
    const start = BigInt(mark.rowid) - MARK_CONTEXT_ROWS - 1n;
    return start > 0n ? start : null;
  };

  const loadRows = useCallback(
    (object: SqliteObject, cursor: string | null) => {
      if (!db) return;
      rowsAbort.current?.abort();
      const controller = new AbortController();
      rowsAbort.current = controller;
      const key = objectKey(object);
      setRowsState((previous) =>
        previous && previous.key === key && cursor !== null
          ? { ...previous, loading: true, error: null }
          : { key, columns: object.columns.map((column) => column.name), rows: [], cursor: null, done: false, loading: true, error: null, truncatedCells: 0, dropped: 0 }
      );
      // The table of the marked row opens shortly before that row; the rows before it are named below the table.
      const from = cursor === null ? markStart(object) : null;
      db.readRows(object, { limit: PAGE_ROWS, cursor, afterRowId: from, signal: controller.signal })
        .then((page) => {
          if (controller.signal.aborted) return;
          setRowsState((previous) => {
            const base = previous && previous.key === key && cursor !== null ? previous : null;
            const all = base ? [...base.rows, ...page.rows] : page.rows;
            const drop = Math.max(0, all.length - MAX_KEPT_ROWS);
            return {
              key,
              columns: base && base.columns.length > page.columns.length ? base.columns : page.columns,
              rows: drop ? all.slice(drop) : all,
              dropped: (base?.dropped ?? 0) + drop,
              cursor: page.nextCursor,
              done: page.done,
              loading: false,
              error: null,
              truncatedCells: (base?.truncatedCells ?? 0) + page.truncatedCells
            };
          });
        })
        .catch((error: unknown) => {
          if (isAbort(error, controller.signal)) return;
          setRowsState((previous) =>
            previous && previous.key === key ? { ...previous, loading: false, error: describeError(error) } : previous
          );
        });
    },
    [db, mark?.table, mark?.rowid, fromStart]
  );

  // Table selected: load first rows; the fetch for the previous table is aborted.
  useEffect(() => {
    setDetail(null);
    if (!selected || !selected.readable) {
      rowsAbort.current?.abort();
      setRowsState(null);
      return;
    }
    loadRows(selected, null);
    return () => rowsAbort.current?.abort();
  }, [selected, loadRows]);

  const onListKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (objects.length === 0) return;
    const current = objects.findIndex((object) => objectKey(object) === selectedKey);
    let next = current;
    if (event.key === "ArrowDown") next = Math.min(objects.length - 1, current + 1);
    else if (event.key === "ArrowUp") next = Math.max(0, current - 1);
    else if (event.key === "Home") next = 0;
    else if (event.key === "End") next = objects.length - 1;
    else return;
    event.preventDefault();
    const target = objects[next];
    if (!target) return;
    const key = objectKey(target);
    setSelectedKey(key);
    optionRefs.current.get(key)?.focus();
  };

  if (database.status === "error" && database.url === contentUrl) {
    return (
      <p className="sqlite-pane__status" role="alert">
        {database.message}
      </p>
    );
  }
  if (!db) {
    return (
      <p className="sqlite-pane__status" role="status">
        {t("Reading database …")}
      </p>
    );
  }

  const header = db.header;
  const markedTable = !!mark?.table && !!selected && selected.type === "table" && selected.name.toLowerCase() === mark.table.toLowerCase();
  const isMarked = (rowid: string) => markedTable && rowid === mark!.rowid;
  const skipped = markedTable && selected ? markStart(selected) : null;
  const rows = rowsState && selected && rowsState.key === objectKey(selected) ? rowsState : null;
  const userTables = db.objects.filter((object) => object.type === "table" && !object.system).length;

  return (
    <div className="sqlite-pane">
      <dl className="sqlite-pane__meta" aria-label={t("Database header")}>
        <div>
          <dt>{t("Page size")}</dt>
          <dd>{t("{n} bytes", { n: formatCount(header.pageSize) })}</dd>
        </div>
        <div>
          <dt>{t("Encoding")}</dt>
          <dd>{header.textEncoding}</dd>
        </div>
        <div>
          <dt>{t("Pages")}</dt>
          <dd>{header.declaredPageCount !== null ? formatCount(header.declaredPageCount) : header.pageCount !== null ? formatCount(header.pageCount) : t("unknown")}</dd>
        </div>
        <div>
          <dt>user_version</dt>
          <dd>{header.userVersion}</dd>
        </div>
        {header.applicationId !== 0 ? (
          <div>
            <dt>application_id</dt>
            <dd>{header.applicationId}</dd>
          </div>
        ) : null}
        {header.walMode ? (
          <div>
            <dt>Journal</dt>
            <dd>WAL</dd>
          </div>
        ) : null}
        {header.sqliteVersion ? (
          <div>
            <dt>SQLite</dt>
            <dd>{header.sqliteVersion}</dd>
          </div>
        ) : null}
      </dl>
      <ul className="sqlite-pane__hints">
        <li>{t("State of the main file, read-only; deleted records are not recovered here.")}</li>
        {header.warnings.map((warning) => (
          <li key={warning} className="sqlite-pane__hint--warn">
            {sqliteWarningText(warning)}
          </li>
        ))}
      </ul>

      <div className="sqlite-pane__body">
        <div
          className="sqlite-pane__list"
          role="listbox"
          aria-label={t("Tables and other objects ({n} tables)", { n: formatCount(userTables) })}
          aria-orientation="vertical"
          onKeyDown={onListKeyDown}
        >
          {objects.map((object) => {
            const key = objectKey(object);
            const active = key === selectedKey;
            return (
              <button
                key={key}
                type="button"
                role="option"
                aria-selected={active}
                tabIndex={active || (selectedKey === null && object === objects[0]) ? 0 : -1}
                ref={(element) => {
                  if (element) optionRefs.current.set(key, element);
                  else optionRefs.current.delete(key);
                }}
                className={`sqlite-pane__option${active ? " is-active" : ""}${object.system ? " is-system" : ""}`}
                onClick={() => setSelectedKey(key)}
                title={object.name}
              >
                <span className="sqlite-pane__option-name">{object.name}</span>
                <span className="sqlite-pane__option-kind">
                  {KIND_LABEL[object.type]()}
                  {object.type === "table" && !object.readable ? ` · ${t("cannot be shown")}` : ""}
                </span>
              </button>
            );
          })}
        </div>

        <div className="sqlite-pane__content">
          {!selected ? (
            <p className="sqlite-pane__status">{t("The database contains no objects.")}</p>
          ) : (
            <>
              <div className="sqlite-pane__title">
                <strong>{selected.name}</strong>
                <span className="sqlite-pane__muted">
                  {KIND_LABEL[selected.type]()}
                  {selected.type !== "table" && selected.tableName !== selected.name ? ` ${t("on {table}", { table: selected.tableName })}` : ""}
                  {selected.rootPage > 0 ? ` · ${t("root page {n}", { n: formatCount(selected.rootPage) })}` : ""}
                </span>
              </div>
              {selected.sql ? (
                <details className="sqlite-pane__sql" open={!selected.readable && selected.type !== "table"}>
                  <summary>{t("CREATE statement")}</summary>
                  <pre>{selected.sql}</pre>
                </details>
              ) : null}
              {!selected.readable ? (
                <p className="sqlite-pane__status">
                  {selected.type === "table" ? `${t("Table")} ${sqliteReasonText(SQLITE_UNREADABLE_HINT)}.` : sqliteReasonText(selected.unreadableReason ?? "")}
                </p>
              ) : !rows ? (
                <p className="sqlite-pane__status" role="status">
                  {t("Reading rows …")}
                </p>
              ) : (
                <>
                  {rows.rows.length === 0 && !rows.loading && !rows.error ? (
                    <p className="sqlite-pane__status">{t("The table contains no rows.")}</p>
                  ) : rows.rows.length > 0 ? (
                    <div className="sqlite-pane__scroll" tabIndex={0} role="region" aria-label={t("Rows of table {table}", { table: selected.name })}>
                      <table className="sqlite-pane__table">
                        <thead>
                          <tr>
                            <th scope="col" className="sqlite-pane__rowid">
                              rowid
                            </th>
                            {rows.columns.map((column, index) => (
                              <th key={index} scope="col">
                                {sqliteColumnText(column, index, selected.columns.length)}
                              </th>
                            ))}
                          </tr>
                        </thead>
                        <tbody>
                          {rows.rows.map((row, rowIndex) => (
                            // Index as key: append-only, and damaged files can return duplicate rowids.
                            <tr key={rowIndex} className={isMarked(row.rowid) ? "is-marked" : undefined} aria-current={isMarked(row.rowid) ? "true" : undefined}>
                              <th scope="row" className="sqlite-pane__rowid">
                                {row.rowid}
                              </th>
                              {row.error ? (
                                <td colSpan={Math.max(1, rows.columns.length)} className="sqlite-pane__row-error">
                                  {row.failure ? sqliteErrorText(row.failure) : row.error}
                                </td>
                              ) : (
                                rows.columns.map((column, index) => {
                                  const value = row.values[index] ?? { kind: "missing" as const };
                                  return (
                                    <td key={index}>
                                      <ValueCell value={value} onExpand={() => setDetail({ rowid: row.rowid, column, value })} />
                                    </td>
                                  );
                                })
                              )}
                            </tr>
                          ))}
                        </tbody>
                      </table>
                    </div>
                  ) : null}
                  {detail ? (
                    <div className="sqlite-pane__detail" role="group" aria-label={t("Cell value")}>
                      <div className="sqlite-pane__detail-head">
                        <span>
                          rowid {detail.rowid} · {detail.column}
                          {detail.value.kind === "text" || detail.value.kind === "blob"
                            ? ` · ${t("{n} bytes", { n: formatCount(detail.value.byteLength) })}`
                            : ""}
                        </span>
                        <button type="button" onClick={() => setDetail(null)}>
                          {t("Close")}
                        </button>
                      </div>
                      <pre>{detail.value.kind === "blob" ? (detail.value.hex.match(/.{1,64}/g)?.join("\n") ?? "") : detail.value.kind === "text" ? detail.value.text : sqliteValueText(detail.value)}</pre>
                      {detail.value.kind === "text" && detail.value.truncatedBytes > 0 ? (
                        <p className="sqlite-pane__muted">… ({t("{n} bytes truncated", { n: formatCount(detail.value.truncatedBytes) })})</p>
                      ) : null}
                      {detail.value.kind === "blob" && detail.value.shownBytes < detail.value.byteLength ? (
                        <p className="sqlite-pane__muted">
                          {t("Excerpt: the first {shown} of {total} bytes.", { shown: formatCount(detail.value.shownBytes), total: formatCount(detail.value.byteLength) })}
                        </p>
                      ) : null}
                    </div>
                  ) : null}
                  {rows.error ? (
                    <p className="sqlite-pane__status sqlite-pane__status--error" role="alert">
                      {rows.error}
                    </p>
                  ) : null}
                  {markedTable ? (
                    <p className="sqlite-pane__mark-note">
                      {t("The marked row (rowid {n}) is the row this record was read from.", { n: mark!.rowid })}
                      {skipped !== null ? ` ${t("Shown from rowid {n} on.", { n: String(skipped + 1n) })}` : ""}{" "}
                      {skipped !== null ? (
                        <button type="button" className="st-link" onClick={() => setFromStart(true)}>
                          {t("Show from the start")}
                        </button>
                      ) : null}
                    </p>
                  ) : null}
                  <div className="sqlite-pane__footer">
                    <span role="status">
                      {rows.loading
                        ? t("Reading rows …")
                        : rows.done
                          ? skipped !== null
                            ? t("{n} rows, up to the end of the table", { n: formatCount(rows.dropped + rows.rows.length) })
                            : t("{n} rows (complete)", { n: formatCount(rows.dropped + rows.rows.length) })
                          : t("at least {n} rows – more available", { n: formatCount(rows.dropped + rows.rows.length) })}
                      {rows.dropped > 0 ? ` · ${t("only the last {n} are kept; the first {dropped} are no longer shown", { n: formatCount(rows.rows.length), dropped: formatCount(rows.dropped) })}` : ""}
                      {rows.truncatedCells > 0 ? ` · ${t("{n} cells truncated", { n: formatCount(rows.truncatedCells) })}` : ""}
                    </span>
                    {!rows.done ? (
                      <button
                        type="button"
                        className="sqlite-pane__more"
                        disabled={rows.loading}
                        onClick={() => loadRows(selected, rows.rows.length > 0 ? rows.cursor : null)}
                      >
                        {rows.error ? t("Try again") : t("{n} more rows", { n: PAGE_ROWS })}
                      </button>
                    ) : null}
                  </div>
                </>
              )}
            </>
          )}
        </div>
      </div>
    </div>
  );
}
