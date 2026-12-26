// Files of a listing loaded where the table is (files-04): a folder with 150 000 files is
// reachable at any position by dragging the scrollbar, without loading everything before it. Pages
// of the file list are fetched for the rows in view (a sparse cache like the records table), the
// earlier versions opened below a file are inserted after its row.

import { useEffect, useMemo, useRef, useState } from "react";
import type { FileEntry, FileListing, FileVersionRow } from "../adapter";
import type { RowSource } from "../components/DataTable";
import { isAbort } from "../hooks";

/** Rows per request (the server caps a page at 5000). */
export const FILE_PAGE = 2000;
/** Pages kept in memory; those far from the view go first. */
const KEEP_PAGES = 40;
/** A page that failed is asked for again after this time, this many times in a row. */
const RETRY_MS = 5000;
const RETRIES = 5;
/** Rest after a jump (scrollbar drag) before pages are fetched. */
const JUMP_MS = 80;

/** Table row: file, folder or opened version of a file. */
export type FileRow = FileEntry & { versionOf?: string; compare?: FileVersionRow["compare"]; source?: string; snapshot?: number };

export type FetchFiles = (offset: number, limit: number, signal: AbortSignal) => Promise<FileListing>;

/** A file listing as a windowed table source. */
export type FileSource = RowSource<FileRow> & {
  /** Loaded rows in table order (folders, files, opened versions): previous/next, the size bar. */
  loaded: FileRow[];
  /** Number of files of the listing. */
  totalFiles: number;
};

type Store = { key: string; pages: Map<number, FileEntry[]>; inflight: Map<number, AbortController>; range: [number, number] };

/**
 * `listing`: the first answer (its first files); `dirs`: its folder rows in table order. `key`: identity of the listing
 * (folder, search, order): a new key starts an empty cache. `fetchFiles` loads more files.
 */
export function useFileSource(listing: FileListing | null, dirs: FileRow[], key: string, fetchFiles: FetchFiles, expanded: Record<string, FileVersionRow[] | "loading" | "error">, differingOnly: boolean, onError: (msg: string, retry: () => void) => void): FileSource {
  const store = useRef<Store>({ key: "", pages: new Map(), inflight: new Map(), range: [0, 0] });
  const [tick, setTick] = useState(0);
  const fetchRef = useRef(fetchFiles);
  fetchRef.current = fetchFiles;
  const errRef = useRef(onError);
  errRef.current = onError;
  const timer = useRef<number | null>(null);
  /** Pages failed in a row, and the timer that asks for the last one again. */
  const misses = useRef(0);
  const retryTimer = useRef<number | null>(null);

  // A new listing: start over with its first files as the first pages.
  const s = store.current;
  if (listing && s.key !== `${key}|${listing.totalFiles}|${listing.files.length}`) {
    for (const ac of s.inflight.values()) ac.abort();
    s.key = `${key}|${listing.totalFiles}|${listing.files.length}`;
    s.pages = new Map();
    s.inflight = new Map();
    for (let p = 0; p * FILE_PAGE < listing.files.length; p++) s.pages.set(p, listing.files.slice(p * FILE_PAGE, (p + 1) * FILE_PAGE));
  }
  useEffect(
    () => () => {
      for (const ac of store.current.inflight.values()) ac.abort();
      if (timer.current !== null) window.clearTimeout(timer.current);
      if (retryTimer.current !== null) window.clearTimeout(retryTimer.current);
    },
    []
  );

  const totalFiles = listing?.totalFiles ?? 0;
  const complete = (p: number, rows: FileEntry[] | undefined) => !!rows && (rows.length === FILE_PAGE || p * FILE_PAGE + rows.length >= totalFiles);

  const fetchPage = (p: number) => {
    const st = store.current;
    if (st.inflight.has(p) || complete(p, st.pages.get(p)) || p * FILE_PAGE >= totalFiles) return;
    const ac = new AbortController();
    st.inflight.set(p, ac);
    const at = st.key;
    fetchRef
      .current(p * FILE_PAGE, FILE_PAGE, ac.signal)
      .then((l) => {
        if (store.current.key !== at) return;
        misses.current = 0;
        store.current.pages.set(p, l.files);
        // Keep the pages nearest to the view.
        const [a, b] = store.current.range;
        const mid = Math.floor((a + b) / 2 / FILE_PAGE);
        if (store.current.pages.size > KEEP_PAGES) {
          const far = [...store.current.pages.keys()].sort((x, y) => Math.abs(y - mid) - Math.abs(x - mid));
          for (const k of far.slice(0, store.current.pages.size - KEEP_PAGES)) if (k !== 0) store.current.pages.delete(k);
        }
        setTick((n) => n + 1);
      })
      .catch((e: Error) => {
        if (isAbort(e) || store.current.key !== at) return;
        // The rows in view stay empty: they are asked for again, not only after scrolling.
        const again = () => {
          if (store.current.key !== at) return;
          const [a, b] = store.current.range;
          for (let q = Math.floor(a / FILE_PAGE); q * FILE_PAGE < b; q++) pageRef.current(q);
        };
        // Said once at the start and once when it is given up; "Try again" starts over.
        if (misses.current === 0 || misses.current === RETRIES)
          errRef.current(e.message, () => {
            misses.current = 0;
            again();
          });
        misses.current++;
        if (retryTimer.current !== null) window.clearTimeout(retryTimer.current);
        if (misses.current <= RETRIES) retryTimer.current = window.setTimeout(again, RETRY_MS);
      })
      .finally(() => {
        if (store.current.inflight.get(p) === ac) store.current.inflight.delete(p);
      });
  };

  const pageRef = useRef(fetchPage);
  pageRef.current = fetchPage;

  return useMemo<FileSource>(() => {
    const st = store.current;
    const fileAt = (i: number): FileEntry | undefined => st.pages.get(Math.floor(i / FILE_PAGE))?.[i % FILE_PAGE];
    // Opened versions of loaded files, by file position.
    const groups: Array<{ at: number; rows: FileRow[] }> = [];
    const posOf = new Map<string, number>();
    for (const [p, rows] of st.pages) rows.forEach((f, i) => posOf.set(f.orig ?? f.path, p * FILE_PAGE + i));
    for (const [orig, v] of Object.entries(expanded)) {
      const at = posOf.get(orig);
      if (at === undefined || !Array.isArray(v)) continue;
      const f = fileAt(at);
      const rows = v.filter((x) => x.path !== f?.path && (!differingOnly || x.compare !== "same")).map((x) => ({ ...x, name: x.name, versionOf: orig }) as FileRow);
      if (rows.length) groups.push({ at, rows });
    }
    groups.sort((a, b) => a.at - b.at);
    const extra = groups.reduce((n, g) => n + g.rows.length, 0);
    const D = dirs.length;
    /** File position (and version row) of a display position after the folders. */
    const resolve = (d: number): { file: number; child?: FileRow } => {
      let shift = 0;
      for (const g of groups) {
        const parent = g.at + shift;
        if (d <= parent) break;
        if (d <= parent + g.rows.length) return { file: g.at, child: g.rows[d - parent - 1] };
        shift += g.rows.length;
      }
      return { file: d - shift };
    };
    const toDisplay = (file: number) => D + groups.reduce((d, g) => (g.at < file ? d + g.rows.length : d), file);
    const at = (i: number): FileRow | undefined => {
      if (i < D) return dirs[i];
      const x = resolve(i - D);
      return x.child ?? fileAt(x.file);
    };
    const loaded: FileRow[] = [...dirs];
    const ordered = [...st.pages.entries()].sort((a, b) => a[0] - b[0]);
    for (const [p, rows] of ordered)
      rows.forEach((f, i) => {
        loaded.push(f);
        const g = groups.find((x) => x.at === p * FILE_PAGE + i);
        if (g) loaded.push(...g.rows);
      });
    return {
      count: D + totalFiles + extra,
      totalFiles,
      loaded,
      at,
      indexOfKey: (k) => {
        const i = dirs.findIndex((r) => `${r.kind}:${r.path}` === k);
        if (i >= 0) return i;
        for (const [p, rows] of st.pages) {
          const j = rows.findIndex((r) => `${r.kind}:${r.path}` === k);
          if (j >= 0) return toDisplay(p * FILE_PAGE + j);
        }
        for (const g of groups) {
          const j = g.rows.findIndex((r) => `${r.kind}:${r.path}` === k);
          if (j >= 0) return toDisplay(g.at) + 1 + j;
        }
        return -1;
      },
      setRange: (first, last) => {
        const a = resolve(Math.max(0, first - D)).file;
        const b = resolve(Math.max(0, last - D)).file + 1;
        st.range = [a, b];
        if (timer.current !== null) window.clearTimeout(timer.current);
        timer.current = window.setTimeout(() => {
          // Requests for pages out of view are dropped (the server stops them).
          const want = new Set<number>();
          for (let p = Math.floor(a / FILE_PAGE); p * FILE_PAGE < Math.min(b, totalFiles); p++) want.add(p);
          for (const [p, ac] of st.inflight) if (!want.has(p)) (ac.abort(), st.inflight.delete(p));
          for (const p of want) fetchPage(p);
        }, JUMP_MS);
      },
      load: (i) => {
        const r = at(i);
        if (r || i < D) return Promise.resolve(r);
        const file = resolve(i - D).file;
        const p = Math.floor(file / FILE_PAGE);
        const key0 = st.key;
        return fetchRef
          .current(p * FILE_PAGE, FILE_PAGE, new AbortController().signal)
          .then((l) => {
            if (store.current.key !== key0) return undefined;
            store.current.pages.set(p, l.files);
            setTick((n) => n + 1);
            return l.files[file % FILE_PAGE];
          })
          .catch((e: Error) => {
            if (store.current.key === key0) errRef.current(e.message, () => pageRef.current(p));
            return undefined;
          });
      }
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [tick, listing, dirs, expanded, differingOnly, totalFiles]);
}
